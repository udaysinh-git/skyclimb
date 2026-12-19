//! Gestures on a picture: `act` with window `cN`, op `drag` and a value in the text form of
//! `skyclimb_input::gesture` ("circle 640,360 r200 t700", "path 10,10 80,40 120,10", "line 300,40",
//! "hold 800"). Points and radii are the picture's pixels; `ref` ("x,y"), when given, is the point
//! the text leaves out (a circle's centre, a line's start, where to hold). The path is mapped to
//! screen pixels with the capture's own scale (a window picture follows the window if it moved) and
//! drawn by the guarded injector in one press-move-release, sampled at 240 Hz on a high-resolution
//! timer.
//!
//! The same fences as a click at a picture point: never on skyclimb's own windows or a password
//! field, never after a stop, only while `--drag` is on. A gesture has no element to ask about, so it
//! runs at the bypass level (the default) and is refused at the levels that ask.

use std::sync::atomic::Ordering;
use std::time::Instant;

use skyclimb_input::gesture::{self, Pt};
use skyclimb_input::{Injector, Status, Target};

use super::{CLICK_MAX_AGE, Capture, lookup};
use crate::act::{Engine, GUIDE_REFUSAL};
use crate::approve;
use crate::keys;
use crate::log::V;
use crate::sys::win32;

/// The picture-to-screen map for one capture: the continuous position of a picture point, so the
/// centre of picture pixel (x, y) lands on the screen pixel a click there would use. `dx`, `dy`: how
/// far the pictured window moved since.
fn mapper(c: &Capture, dx: f64, dy: f64) -> impl Fn(Pt) -> Pt + '_ {
    move |p: Pt| {
        Pt::new(
            c.src[0] as f64 + (p.x + 0.5) * c.kx() - 0.5 + dx,
            c.src[1] as f64 + (p.y + 0.5) * c.ky() - 0.5 + dy,
        )
    }
}

/// "x,y" with fractions kept.
fn anchor(s: &str) -> Result<Pt, String> {
    let v: Vec<f64> = s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|_| format!("{s:?}: a picture point is \"x,y\""))?;
    match v.as_slice() {
        [x, y] if x.is_finite() && y.is_finite() => Ok(Pt::new(*x, *y)),
        _ => Err(format!("{s:?}: a picture point is \"x,y\"")),
    }
}

/// Gesture words: a value that starts with one of these, or with a point, is a gesture.
const WORDS: &[&str] = &["circle", "ellipse", "arc", "line", "path", "curve", "bezier", "hold", "press"];

/// Whether an `act` value on a picture is a gesture rather than a click kind (double, right).
pub fn is_gesture(value: &str) -> bool {
    let w = value.split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
    WORDS.contains(&w.as_str()) || anchor(&w).is_ok()
}

/// The first word of the text, for the reply.
fn kind_of(value: &str) -> &str {
    let w = value.split_whitespace().next().unwrap_or("drag");
    if w.contains(',') { "drag" } else { w }
}

/// Every pixel of the path inside `area` (left, top, right, bottom)?
fn inside_all(px: &[(std::time::Duration, skyclimb_input::Point)], area: [i32; 4]) -> Option<skyclimb_input::Point> {
    px.iter()
        .map(|p| p.1)
        .find(|p| p.x < area[0] || p.y < area[1] || p.x >= area[2] || p.y >= area[3])
}

impl Engine {
    /// `act` window cN, op drag: draws the gesture in `value` (see the module comment).
    pub fn gesture_picture(&mut self, cap: &str, at: Option<&str>, value: &str, _approval: Option<String>) -> Result<String, String> {
        let t0 = Instant::now();
        if self.guide_mode() {
            return Err(GUIDE_REFUSAL.into());
        }
        if !keys::DRAG.load(Ordering::Relaxed) {
            return Err(keys::DRAG_OFF.into());
        }
        if self.gcfg.mode != approve::Mode::Bypass {
            return Err("refused: a gesture on a picture runs only when the user has approvals set to never ask; nothing was sent".into());
        }
        let c = lookup(cap)?;
        let age = c.at.elapsed();
        if age > CLICK_MAX_AGE {
            return Err(format!("refused: c{} is {} s old; take a new picture first", c.id, age.as_secs()));
        }
        let anchor = at.map(anchor).transpose()?;
        let text = gesture::parse(value, anchor)?;
        // A window picture: the window may have moved since; the path moves with it.
        let (mut dx, mut dy) = (0, 0);
        if c.hwnd != 0 {
            if !win32::is_window(c.hwnd) || win32::is_minimized(c.hwnd) {
                return Err(format!("refused: the window in c{} is gone or minimized; nothing was sent", c.id));
            }
            let f = win32::frame_bounds(c.hwnd)
                .or_else(|| win32::window_rect(c.hwnd))
                .unwrap_or(c.frame);
            (dx, dy) = (f[0] - c.frame[0], f[1] - c.frame[1]);
        }
        let spec = text.to_spec(mapper(&c, dx as f64, dy as f64), c.kx(), c.ky());
        let px = spec.pixels();
        let area = [c.src[0] + dx, c.src[1] + dy, c.src[2] + dx, c.src[3] + dy];
        if let Some(p) = inside_all(&px, area) {
            return Err(format!(
                "refused: the gesture leaves c{} (screen {},{}); keep every point inside the picture; nothing was sent",
                c.id, p.x, p.y
            ));
        }
        let (start, end) = match (px.first(), px.last()) {
            (Some(a), Some(b)) => (a.1, b.1),
            _ => return Err("the gesture has no points".into()),
        };
        // Never over skyclimb's own windows anywhere along the path.
        let step = (px.len() / 24).max(1);
        for (_, p) in px.iter().step_by(step).chain(std::iter::once(&px[px.len() - 1])) {
            let root = win32::root_window_at_physical(p.x, p.y);
            if win32::is_own_ui_window(root) {
                return Err("refused: the gesture crosses one of skyclimb's own windows; nothing was sent".into());
            }
        }
        let hit = self.point_xy(start.x, start.y)?;
        if win32::is_own_ui_window(hit.top) {
            return Err("refused: that is one of skyclimb's own windows; nothing was sent".into());
        }
        if hit.node.password {
            return Err("refused: the gesture starts on a password field; nothing was sent".into());
        }
        if win32::session_locked() {
            return Err("the session is locked: synthetic input is impossible".into());
        }
        let (fg, _) = self.keys.foreground(hit.top, &[])?;
        let stop = self.safety.stop.clone();
        let mut inj = Injector::live();
        inj.set_stop(stop.clone())
            .set_policy(Box::new(|a| keys::policy_verdict(a.consequence(), keys::bypass_on())))
            .set_restore_pointer(true)
            .set_target(Target::Window(fg))
            .set_point_check(Some(keys::point_check(keys::PointSig::of(&hit.node), None)))
            .pin_generation(Some(self.gcfg.generation.load(Ordering::SeqCst)));
        if let Some(m) = self.safety.monitor.as_ref() {
            inj.attach(m);
        }
        {
            let g = inj.guard_mut();
            g.quiet_ms = 0;
            g.allow_unknown_integrity = true;
        }
        keys::user_busy_wait(&stop);
        let o = inj.gesture(&spec);
        drop(inj);
        let ms = o.elapsed_us / 1000;
        self.record(&[
            ("op", V::S("gesture")),
            ("points", V::U(px.len() as u64)),
            ("duration_ms", V::U(spec.duration_ms)),
            ("us", V::U(t0.elapsed().as_micros() as u64)),
        ]);
        let what = format!(
            "{} on c{} from {},{} to {},{}",
            kind_of(value),
            c.id,
            start.x,
            start.y,
            end.x,
            end.y
        );
        let note = o.note.map(|n| format!(" ({n})")).unwrap_or_default();
        match o.status {
            Status::Done => Ok(format!("drew {what}: {} points, {ms} ms{note}\n", o.sent)),
            Status::Stopped => Err(format!("stopped: {what} after {} of {} points{note}", o.sent, o.total)),
            Status::Refused(r) => Err(format!("refused: {what}: {}; nothing was sent", keys::reason(&r))),
            Status::Partial { sent, total, reason } => {
                Err(format!("{what}: {sent} of {total} points, then {}{note}", keys::reason(&reason)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(src: [i32; 4], w: u32, h: u32) -> Capture {
        Capture {
            id: 3,
            src,
            w,
            h,
            display: 0,
            hwnd: 0,
            frame: [0; 4],
            at: Instant::now(),
        }
    }

    #[test]
    fn a_picture_circle_lands_on_the_screen_where_a_click_would() {
        // A 2560x1440 display left of the primary, pictured at 1280x720 (two pixels a step).
        let c = cap([-2560, -200, 0, 1240], 1280, 720);
        let g = gesture::parse("circle 640,360 r200", None).unwrap();
        let s = g.to_spec(mapper(&c, 0.0, 0.0), c.kx(), c.ky());
        let gesture::Shape::Arc { c: centre, rx, ry, .. } = s.shape else {
            panic!()
        };
        assert_eq!((rx, ry), (400.0, 400.0));
        // The centre is the click pixel of the same picture point.
        let (px, py) = c.point(640, 360).unwrap();
        assert!(
            (centre.x - px as f64).abs() <= 0.5 && (centre.y - py as f64).abs() <= 0.5,
            "{centre:?} vs {px},{py}"
        );
        // Every pixel of the path is on the display and within half a pixel of the radius.
        let pts = s.pixels();
        assert!(inside_all(&pts, c.src).is_none());
        for (_, p) in &pts {
            let d = (p.x as f64 - centre.x).hypot(p.y as f64 - centre.y);
            assert!((d - 400.0).abs() <= 0.5);
        }
        // At 125 %: a 2400x1350 display pictured at 1280x720.
        let c = cap([0, 0, 2400, 1350], 1280, 720);
        let s = g.to_spec(mapper(&c, 0.0, 0.0), c.kx(), c.ky());
        let gesture::Shape::Arc { rx, ry, .. } = s.shape else { panic!() };
        assert!((rx - 375.0).abs() < 1e-9 && (ry - 375.0).abs() < 1e-9);
        // A path off the picture is found.
        let g = gesture::parse("line 10,10 1279,719", None).unwrap();
        assert!(inside_all(&g.to_spec(mapper(&c, 0.0, 0.0), c.kx(), c.ky()).pixels(), c.src).is_none());
        let g = gesture::parse("circle 20,20 r50", None).unwrap();
        assert!(inside_all(&g.to_spec(mapper(&c, 0.0, 0.0), c.kx(), c.ky()).pixels(), c.src).is_some());
    }

    #[test]
    fn ref_points_and_reply_words() {
        assert_eq!(anchor("12.5, 7").unwrap(), Pt::new(12.5, 7.0));
        assert!(anchor("12").is_err() && anchor("a,b").is_err());
        assert_eq!(kind_of("circle r5"), "circle");
        assert_eq!(kind_of("300,40"), "drag");
        for g in ["circle r5", "Path 1,1 2,2", "hold 800", "300,40", "line 4,4"] {
            assert!(is_gesture(g), "{g}");
        }
        for c in ["double", "right", "", "click"] {
            assert!(!is_gesture(c), "{c}");
        }
        // The ref stands in for the centre.
        let g = gesture::parse("circle r10", Some(anchor("100,50").unwrap())).unwrap();
        assert!(matches!(g.shape, gesture::Shape::Arc { c, .. } if c == Pt::new(100.0, 50.0)));
    }
}
