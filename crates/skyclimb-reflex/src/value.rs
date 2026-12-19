//! Values a rule computes with: numbers, strings, booleans, nothing, and things (an element, a
//! blob of colour, a window) with a box, text and velocity.

use std::fmt::Write;

/// An integer rectangle: x, y, width, height. Screen pixels inside the runtime, the model's own
/// coordinates (window or picture pixels) inside rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let l = self.x.max(o.x);
        let t = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        (r > l && b > t).then(|| Rect::new(l, t, r - l, b - t))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let l = self.x.min(o.x);
        let t = self.y.min(o.y);
        let r = self.right().max(o.right());
        let b = self.bottom().max(o.bottom());
        Rect::new(l, t, r - l, b - t)
    }

    /// Centre, rounded toward the top left.
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    /// Touching or overlapping (shared edges count), for joining blobs.
    pub fn touches(&self, o: &Rect) -> bool {
        self.x <= o.right() && o.x <= self.right() && self.y <= o.bottom() && o.y <= self.bottom()
    }
}

/// Maps the model's coordinates to screen pixels: `screen = origin + model * scale`. A program armed
/// on a window uses the window's top left and scale 1; one armed on a picture `cN` uses the
/// picture's own origin and scale, so the numbers in the rule are the ones the model saw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub origin: (i32, i32),
    pub scale: f64,
}

impl Default for Frame {
    fn default() -> Self {
        Frame {
            origin: (0, 0),
            scale: 1.0,
        }
    }
}

impl Frame {
    pub fn to_screen(&self, x: f64, y: f64) -> (i32, i32) {
        (
            self.origin.0 + (x * self.scale).round() as i32,
            self.origin.1 + (y * self.scale).round() as i32,
        )
    }

    pub fn rect_to_screen(&self, r: Rect) -> Rect {
        let (x, y) = self.to_screen(r.x as f64, r.y as f64);
        let (x2, y2) = self.to_screen(r.right() as f64, r.bottom() as f64);
        Rect::new(x, y, x2 - x, y2 - y)
    }

    pub fn from_screen(&self, x: i32, y: i32) -> (f64, f64) {
        ((x - self.origin.0) as f64 / self.scale, (y - self.origin.1) as f64 / self.scale)
    }

    pub fn rect_from_screen(&self, r: Rect) -> Rect {
        let (x, y) = self.from_screen(r.x, r.y);
        let (x2, y2) = self.from_screen(r.right(), r.bottom());
        Rect::new(x.round() as i32, y.round() as i32, (x2 - x).round() as i32, (y2 - y).round() as i32)
    }
}

/// Something on screen: an element, a blob of colour, a window, the pointer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thing {
    /// Box (screen pixels from sensors, model coordinates once inside a rule).
    pub rect: Rect,
    /// Name or recognised text. Never a password field's value.
    pub text: String,
    /// Value pattern text when the element has one.
    pub value: Option<String>,
    /// Pixels per second (model units once inside a rule).
    pub vel: (f64, f64),
    pub enabled: bool,
    pub focused: bool,
    pub checked: bool,
    pub password: bool,
    /// Pixels in a blob, or 1.
    pub count: u32,
    /// The element ref (`eN` without the e) when it is a UIA element.
    pub r: Option<u64>,
}

impl Thing {
    pub fn at(rect: Rect) -> Thing {
        Thing {
            rect,
            enabled: true,
            count: 1,
            ..Thing::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    None,
    Bool(bool),
    Num(f64),
    Str(String),
    Thing(Box<Thing>),
}

impl Value {
    pub fn truthy(&self) -> bool {
        match self {
            Value::None => false,
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            Value::Thing(_) => true,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::None => "nothing",
            Value::Bool(_) => "a yes/no",
            Value::Num(_) => "a number",
            Value::Str(_) => "text",
            Value::Thing(_) => "a thing",
        }
    }

    /// Text for interpolation and reports.
    pub fn show(&self) -> String {
        match self {
            Value::None => "none".into(),
            Value::Bool(b) => if *b { "yes" } else { "no" }.into(),
            Value::Num(n) => num(*n),
            Value::Str(s) => s.clone(),
            Value::Thing(t) => {
                let (cx, cy) = t.rect.center();
                let mut s = format!("@{cx},{cy} {}x{}", t.rect.w, t.rect.h);
                if !t.text.is_empty() {
                    let _ = write!(s, " \"{}\"", clip(&t.text, 30));
                }
                s
            }
        }
    }

    /// For reports: strings quoted and clipped.
    pub fn brief(&self) -> String {
        match self {
            Value::Str(s) => format!("\"{}\"", clip(s, 40)),
            v => v.show(),
        }
    }
}

/// A number as short text: integers without a point, others with up to 2 decimals.
pub fn num(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// First `n` characters, with an ellipsis mark when cut.
pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n).collect();
        t.push_str("...");
        t
    }
}

/// Glob match: `*` any run, `?` one character, `#` one digit. Case-insensitive.
pub fn glob(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        let ok = pi < p.len()
            && match p[pi] {
                '?' => true,
                '#' => t[ti].is_ascii_digit(),
                '*' => false,
                c => c == t[ti],
            };
        if ok {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_ops() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Some(Rect::new(5, 5, 5, 5)));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        assert!(a.contains(9, 9) && !a.contains(10, 10));
        assert!(Rect::new(10, 0, 5, 5).touches(&a));
    }

    #[test]
    fn frame_round_trip() {
        let f = Frame {
            origin: (100, 50),
            scale: 2.0,
        };
        assert_eq!(f.to_screen(10.0, 10.0), (120, 70));
        assert_eq!(f.from_screen(120, 70), (10.0, 10.0));
        let r = Rect::new(1, 2, 3, 4);
        assert_eq!(f.rect_from_screen(f.rect_to_screen(r)), r);
    }

    #[test]
    fn glob_cases() {
        assert!(glob("*level 16*", "Now: Level 16 of 48"));
        assert!(glob("score ###", "SCORE 510"));
        assert!(!glob("score ###", "SCORE 51"));
        assert!(glob("a?c", "abc"));
        assert!(!glob("a*d", "abc"));
    }

    #[test]
    fn numbers_print_short() {
        assert_eq!(num(3.0), "3");
        assert_eq!(num(2.5), "2.5");
        assert_eq!(num(1.0 / 3.0), "0.33");
    }
}
