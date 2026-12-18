//! Mouse event generation: virtual-desktop normalisation, buttons, wheel and drag paths.

use crate::event::{InputEvent, mf};
use serde::{Deserialize, Serialize};

/// A point in physical pixels on the virtual desktop (per-monitor DPI aware coordinates, the same
/// space as UI Automation bounding rectangles in a per-monitor aware process).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub fn new(x: i32, y: i32) -> Self {
        Point { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
    X1,
    X2,
}

/// The virtual desktop rectangle in physical pixels and whether the user swapped the buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct MouseEnv {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub swapped: bool,
}

impl MouseEnv {
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.left && p.y >= self.top && p.x < self.left + self.width && p.y < self.top + self.height
    }
}

/// Map a physical pixel to the 0..=65535 range `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`
/// uses. Windows maps a normalised value n back to pixel floor(n * size / 65536), so the smallest
/// n that lands on pixel p is ceil(p * 65536 / size).
pub fn normalize(p: Point, env: &MouseEnv) -> (i32, i32) {
    let axis = |v: i32, origin: i32, size: i32| -> i32 {
        let size = size.max(1) as i64;
        let off = (v - origin).clamp(0, size as i32 - 1) as i64;
        ((off * 65536 + size - 1) / size).min(65535) as i32
    };
    (axis(p.x, env.left, env.width), axis(p.y, env.top, env.height))
}

/// Inverse of [`normalize`], as Windows computes it.
pub fn denormalize(n: (i32, i32), env: &MouseEnv) -> Point {
    Point {
        x: env.left + ((n.0 as i64 * env.width as i64) >> 16) as i32,
        y: env.top + ((n.1 as i64 * env.height as i64) >> 16) as i32,
    }
}

pub fn move_event(p: Point, env: &MouseEnv) -> InputEvent {
    let (x, y) = normalize(p, env);
    InputEvent::mouse(x, y, 0, mf::MOVE | mf::ABSOLUTE | mf::VIRTUALDESK | mf::MOVE_NOCOALESCE)
}

/// A relative move of zero pixels: the pointer stays where it is (acceleration scales zero to zero).
pub fn nudge_event() -> InputEvent {
    InputEvent::mouse(0, 0, 0, mf::MOVE)
}

/// Down and up flags plus mouseData for a logical button. SendInput button flags are physical, so
/// with swapped buttons a logical left click is sent as a physical right click.
pub fn button_flags(b: Button, swapped: bool) -> (u32, u32, i32) {
    let b = match (b, swapped) {
        (Button::Left, true) => Button::Right,
        (Button::Right, true) => Button::Left,
        (b, _) => b,
    };
    match b {
        Button::Left => (mf::LEFTDOWN, mf::LEFTUP, 0),
        Button::Right => (mf::RIGHTDOWN, mf::RIGHTUP, 0),
        Button::Middle => (mf::MIDDLEDOWN, mf::MIDDLEUP, 0),
        Button::X1 => (mf::XDOWN, mf::XUP, 1),
        Button::X2 => (mf::XDOWN, mf::XUP, 2),
    }
}

pub fn button_down(b: Button, env: &MouseEnv) -> InputEvent {
    let (d, _, data) = button_flags(b, env.swapped);
    InputEvent::mouse(0, 0, data, d)
}

pub fn button_up(b: Button, env: &MouseEnv) -> InputEvent {
    let (_, u, data) = button_flags(b, env.swapped);
    InputEvent::mouse(0, 0, data, u)
}

/// Move then `count` down/up pairs in one batch (count 2 is a double click: the system pairs the
/// clicks by time and position, and a single batch keeps both inside the double-click time).
pub fn click_events(p: Point, b: Button, count: u32, env: &MouseEnv) -> Vec<InputEvent> {
    let mut v = vec![move_event(p, env)];
    for _ in 0..count.max(1) {
        v.push(button_down(b, env));
        v.push(button_up(b, env));
    }
    v
}

/// Wheel events in notches: positive `dy` scrolls up (away from the user), positive `dx` right.
pub fn wheel_events(dx: i32, dy: i32) -> Vec<InputEvent> {
    let mut v = Vec::new();
    if dy != 0 {
        v.push(InputEvent::mouse(0, 0, dy.saturating_mul(120), mf::WHEEL));
    }
    if dx != 0 {
        v.push(InputEvent::mouse(0, 0, dx.saturating_mul(120), mf::HWHEEL));
    }
    v
}

/// Intermediate points from `from` (excluded) to `to` (included), evenly spaced.
pub fn drag_path(from: Point, to: Point, steps: u32) -> Vec<Point> {
    let steps = steps.max(1) as i64;
    (1..=steps)
        .map(|i| Point {
            x: from.x + ((to.x - from.x) as i64 * i / steps) as i32,
            y: from.y + ((to.y - from.y) as i64 * i / steps) as i32,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> MouseEnv {
        // Two monitors: a 2560 wide primary and a 1920 wide one on its left.
        MouseEnv {
            left: -1920,
            top: 0,
            width: 4480,
            height: 1440,
            swapped: false,
        }
    }

    #[test]
    fn normalisation_round_trips_every_pixel_on_an_axis() {
        let e = env();
        for x in (e.left..e.left + e.width).step_by(7).chain([e.left, e.left + e.width - 1]) {
            let p = Point::new(x, 700);
            assert_eq!(denormalize(normalize(p, &e), &e), p, "x={x}");
        }
        for y in 0..e.height {
            let p = Point::new(0, y);
            assert_eq!(denormalize(normalize(p, &e), &e), p, "y={y}");
        }
        // Out of range points clamp to the edge instead of wrapping.
        assert_eq!(normalize(Point::new(-99999, 99999), &e), (0, normalize(Point::new(0, 1439), &e).1));
    }

    #[test]
    fn click_sequence_and_swapped_buttons() {
        let e = env();
        let v = click_events(Point::new(10, 10), Button::Left, 2, &e);
        assert_eq!(v.len(), 5);
        let flags: Vec<u32> = v
            .iter()
            .map(|x| if let InputEvent::Mouse { flags, .. } = x { *flags } else { 0 })
            .collect();
        assert_eq!(
            flags[0] & (mf::MOVE | mf::ABSOLUTE | mf::VIRTUALDESK),
            mf::MOVE | mf::ABSOLUTE | mf::VIRTUALDESK
        );
        assert_eq!(&flags[1..], &[mf::LEFTDOWN, mf::LEFTUP, mf::LEFTDOWN, mf::LEFTUP]);
        let sw = MouseEnv { swapped: true, ..e };
        assert_eq!(button_down(Button::Left, &sw), InputEvent::mouse(0, 0, 0, mf::RIGHTDOWN));
        assert_eq!(button_up(Button::X2, &sw), InputEvent::mouse(0, 0, 2, mf::XUP));
    }

    #[test]
    fn wheel_and_drag_path() {
        assert_eq!(wheel_events(0, -3), vec![InputEvent::mouse(0, 0, -360, mf::WHEEL)]);
        assert_eq!(wheel_events(1, 0), vec![InputEvent::mouse(0, 0, 120, mf::HWHEEL)]);
        let p = drag_path(Point::new(0, 0), Point::new(100, -50), 4);
        assert_eq!(
            p,
            vec![Point::new(25, -12), Point::new(50, -25), Point::new(75, -37), Point::new(100, -50)]
        );
        assert_eq!(drag_path(Point::new(1, 1), Point::new(1, 1), 0), vec![Point::new(1, 1)]);
    }
}
