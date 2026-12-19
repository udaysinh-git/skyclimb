//! Pictures for the model and what comes back from them: `snapshot image` of a whole display (by
//! index, the one under the pointer, the one a window is on, or every display) or of one window or
//! element, scaled so the long side is about 1280 px, with a capture id `cN`. Each capture keeps its
//! mapping (the screen rect it shows, the picture size, the window it showed), so `draw` on `cN` and a
//! click at a picture point land on the right screen pixels. Captures live in memory only; the last
//! few are kept.
//!
//! Coordinates in a picture are its own pixels, (0, 0) at the top left. Screen coordinates are
//! physical pixels (the engine is per-monitor DPI aware), so displays at 125 or 150 % and displays left
//! of or above the primary (negative coordinates) need nothing special: a picture maps linearly onto
//! the rect it shows.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::act::{self, Engine, JOB_TIMEOUT, respawn, surfaces, why_unanswered};
use crate::log::V;
use crate::marks::{OnArg, Spec};
use crate::png::{self, Bitmap};
use crate::sys::win32::{self, Hwnd};

/// Gestures drawn on a picture (`act` cN with op drag, or click with a gesture value).
#[path = "gesture.rs"]
pub mod gesture;

/// Long side of a picture by default: 1280x720 for a 16:9 display, about 1229 model tokens.
pub const DEFAULT_SIDE: u32 = 1280;
/// Largest long side a call or `SKYCLIMB_IMAGE_SIDE` may ask for (the model's own limit).
pub const MAX_SIDE: u32 = 1568;
const MIN_SIDE: u32 = 256;
/// Captures kept for draw and click.
const KEEP: usize = 8;
/// A click at a picture point needs a picture this recent: the screen changes.
const CLICK_MAX_AGE: Duration = Duration::from_secs(120);
/// Pictures up to this many pixels go as PNG (exact, small enough); larger ones as JPEG.
const PNG_MAX_PIXELS: u64 = 640 * 640;
const JPEG_QUALITY: u8 = 85;
/// Set in the worker's `max_side` when the caller can take a JPEG (`extras::shot`).
pub const JPEG_OK: u32 = 1 << 31;

/// One picture's mapping back to the screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub id: u32,
    /// What the picture shows: left, top, right, bottom in physical screen pixels.
    pub src: [i32; 4],
    /// Picture size.
    pub w: u32,
    pub h: u32,
    /// Index of the display it is on (as `desk move` counts them).
    pub display: usize,
    /// A window or element picture: the window, and its frame when pictured. 0 for a display.
    pub hwnd: Hwnd,
    pub frame: [i32; 4],
    pub at: Instant,
}

impl Capture {
    fn kx(&self) -> f64 {
        (self.src[2] - self.src[0]) as f64 / self.w.max(1) as f64
    }
    fn ky(&self) -> f64 {
        (self.src[3] - self.src[1]) as f64 / self.h.max(1) as f64
    }

    /// The screen pixel under picture pixel (x, y): the centre of the area it stands for.
    pub fn point(&self, x: i64, y: i64) -> Result<(i32, i32), String> {
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return Err(format!("({x},{y}) is outside c{} ({}x{})", self.id, self.w, self.h));
        }
        let sx = self.src[0] + ((x as f64 + 0.5) * self.kx()).floor() as i32;
        let sy = self.src[1] + ((y as f64 + 0.5) * self.ky()).floor() as i32;
        Ok((sx.min(self.src[2] - 1), sy.min(self.src[3] - 1)))
    }

    /// A picture rect [x, y, w, h] on the screen (left, top, right, bottom), clipped to the picture.
    pub fn rect(&self, r: [i64; 4]) -> Result<[i32; 4], String> {
        let (l, t) = (r[0].clamp(0, self.w as i64), r[1].clamp(0, self.h as i64));
        let (rr, b) = ((r[0] + r[2]).clamp(0, self.w as i64), (r[1] + r[3]).clamp(0, self.h as i64));
        if rr <= l || b <= t {
            return Err(format!(
                "[{},{},{},{}] is outside c{} ({}x{})",
                r[0], r[1], r[2], r[3], self.id, self.w, self.h
            ));
        }
        let sx = |v: i64| self.src[0] + (v as f64 * self.kx()).round() as i32;
        let sy = |v: i64| self.src[1] + (v as f64 * self.ky()).round() as i32;
        Ok([sx(l), sy(t), sx(rr).max(sx(l) + 1), sy(b).max(sy(t) + 1)])
    }

    /// The screen point at picture edge coordinates (x, y), clamped to the picture: for shapes.
    pub fn edge(&self, x: i64, y: i64) -> (i32, i32) {
        let (x, y) = (x.clamp(0, self.w as i64), y.clamp(0, self.h as i64));
        (
            self.src[0] + (x as f64 * self.kx()).round() as i32,
            self.src[1] + (y as f64 * self.ky()).round() as i32,
        )
    }

    /// Where a screen point is in the picture (for checks and tests).
    pub fn image_point(&self, sx: i32, sy: i32) -> (f64, f64) {
        ((sx - self.src[0]) as f64 / self.kx(), (sy - self.src[1]) as f64 / self.ky())
    }
}

/// Picture size for a `w` x `h` source with the long side at most `max`.
pub fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= max || long == 0 {
        return (w, h);
    }
    (
        ((w as u64 * max as u64) / long as u64).max(1) as u32,
        ((h as u64 * max as u64) / long as u64).max(1) as u32,
    )
}

/// What a picture costs the model, about (w*h)/750 tokens.
pub fn tokens(w: u32, h: u32) -> u32 {
    (w as u64 * h as u64).div_ceil(750) as u32
}

/// The display holding (x, y), else the nearest one.
pub fn display_at(mons: &[[i32; 4]], x: i32, y: i32) -> Option<usize> {
    if let Some(i) = mons.iter().position(|m| x >= m[0] && x < m[2] && y >= m[1] && y < m[3]) {
        return Some(i);
    }
    let d = |m: &[i32; 4]| {
        let dx = (m[0] - x).max(0).max(x - (m[2] - 1)) as i64;
        let dy = (m[1] - y).max(0).max(y - (m[3] - 1)) as i64;
        dx * dx + dy * dy
    };
    mons.iter().enumerate().min_by_key(|(_, m)| d(m)).map(|(i, _)| i)
}

/// The display a window rect is mostly on.
pub fn display_of(mons: &[[i32; 4]], r: [i32; 4]) -> Option<usize> {
    let area = |m: &[i32; 4]| {
        let w = (r[2].min(m[2]) - r[0].max(m[0])).max(0) as i64;
        let h = (r[3].min(m[3]) - r[1].max(m[1])).max(0) as i64;
        w * h
    };
    match mons.iter().enumerate().max_by_key(|(_, m)| area(m)) {
        Some((i, m)) if area(m) > 0 => Some(i),
        _ => display_at(mons, (r[0] + r[2]) / 2, (r[1] + r[3]) / 2),
    }
}

/// Which displays a `screen` picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// The one the given window is on, else the one under the pointer.
    Auto,
    Index(usize),
    All,
}

/// What `image` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    Window,
    El(String),
    Screen(Pick),
}

/// Encoding asked for (a check forces PNG to read pixels back exactly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fmt {
    Auto,
    Png,
    Jpeg,
}

/// `image`: `window`, `eN`, or `screen` / `screen N` / `screen all`; then optionally `@SIDE` (long
/// side, 256 to 1568) and `png` or `jpeg`.
pub fn parse_image(s: &str) -> Result<(Want, Option<u32>, Fmt), String> {
    let mut words = s.split_whitespace();
    let first = words.next().unwrap_or_default().to_ascii_lowercase();
    let mut want = match first.as_str() {
        "window" => Want::Window,
        "screen" | "display" => Want::Screen(Pick::Auto),
        r if r.starts_with('e') && r[1..].parse::<u64>().is_ok() => Want::El(r.to_string()),
        _ => return Err(format!("image: window, eN, screen, screen N or screen all, not {s:?}")),
    };
    let (mut side, mut fmt) = (None, Fmt::Auto);
    for w in words {
        let w = w.to_ascii_lowercase();
        match (w.as_str(), &want) {
            ("png", _) => fmt = Fmt::Png,
            ("jpeg" | "jpg", _) => fmt = Fmt::Jpeg,
            (x, _) if x.starts_with('@') => {
                let n: u32 = x[1..].parse().map_err(|_| format!("image: {x:?} is not @SIDE"))?;
                side = Some(n.clamp(MIN_SIDE, MAX_SIDE));
            }
            ("all", Want::Screen(_)) => want = Want::Screen(Pick::All),
            ("pointer" | "front", Want::Screen(_)) => want = Want::Screen(Pick::Auto),
            (x, Want::Screen(_)) if x.parse::<usize>().is_ok() => want = Want::Screen(Pick::Index(x.parse().unwrap_or(0))),
            (x, _) => return Err(format!("image: unexpected {x:?} in {s:?}")),
        }
    }
    Ok((want, side, fmt))
}

/// The long side from `SKYCLIMB_IMAGE_SIDE`, else the default.
pub fn default_side() -> u32 {
    static SIDE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *SIDE.get_or_init(|| {
        std::env::var("SKYCLIMB_IMAGE_SIDE")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .map_or(DEFAULT_SIDE, |n| n.clamp(MIN_SIDE, MAX_SIDE))
    })
}

/// `cN` as a capture number.
pub fn capture_ref(s: &str) -> Option<u32> {
    let s = s.trim();
    s.strip_prefix('c').and_then(|n| n.parse().ok()).filter(|&n| n > 0)
}

static NEXT: AtomicU32 = AtomicU32::new(1);
static KEPT: Mutex<Vec<Capture>> = Mutex::new(Vec::new());
/// For display captures: the top-level windows on the display when it was pictured, front first,
/// with their frames, so a mark drawn on the picture binds to the window it was drawn on.
static UNDER: Mutex<Vec<(u32, Windows)>> = Mutex::new(Vec::new());
/// Top-level windows, front first, with their frames.
type Windows = Vec<(Hwnd, [i32; 4])>;

/// Visible top-level windows overlapping `area`, front first, with their frames (skyclimb's own
/// windows and click-through overlays left out).
fn windows_on(area: [i32; 4]) -> Vec<(Hwnd, [i32; 4])> {
    win32::top_level_windows()
        .into_iter()
        .filter(|&h| {
            let i = win32::info(h);
            i.visible && !i.cloaked && !win32::is_minimized(h)
        })
        .filter(|&h| !win32::is_click_through(h) && !win32::is_own_ui_window(h) && !NEVER_BIND.contains(&win32::class_name(h).as_str()))
        .filter_map(|h| win32::frame_bounds(h).or_else(|| win32::window_rect(h)).map(|r| (h, r)))
        .filter(|(_, r)| overlaps(*r, area))
        .collect()
}

/// The process a test run is limited to (`SKYCLIMB_TEST_ONLY_PID`), if any.
fn test_only_pid() -> Option<u32> {
    std::env::var("SKYCLIMB_TEST_ONLY_PID").ok().and_then(|v| v.trim().parse().ok())
}

/// A test run's picture of a display: everything that is not a visible part of a window of `pid`
/// is painted black (other windows, the desktop, any overlay). Err when none of its windows is on
/// that display, so nothing of the user's is ever sent.
fn keep_only_pid(b: &mut Bitmap, area: [i32; 4], pid: u32) -> Result<(), String> {
    let wins: Vec<([i32; 4], bool)> = win32::top_level_windows()
        .into_iter()
        .filter(|&h| {
            let i = win32::info(h);
            i.visible && !i.cloaked && !win32::is_minimized(h)
        })
        .filter_map(|h| {
            let r = win32::frame_bounds(h).or_else(|| win32::window_rect(h))?;
            overlaps(r, area).then(|| (r, win32::window_pid(h) == pid))
        })
        .collect();
    if !wins.iter().any(|w| w.1) {
        return Err("this test run pictures only its own windows, and none is on that display".into());
    }
    for y in 0..b.h {
        let sy = area[1] + y as i32;
        for x in 0..b.w {
            let sx = area[0] + x as i32;
            let ours = wins
                .iter()
                .find(|(r, _)| sx >= r[0] && sx < r[2] && sy >= r[1] && sy < r[3])
                .is_some_and(|w| w.1);
            if !ours {
                let i = (y as usize * b.w as usize + x as usize) * 4;
                b.px[i] = 0;
                b.px[i + 1] = 0;
                b.px[i + 2] = 0;
            }
        }
    }
    Ok(())
}

/// The desktop is no window to bind a mark to.
const NEVER_BIND: &[&str] = &["Progman", "WorkerW"];

/// Keeps the windows under capture `id` (the oldest go past KEEP).
fn keep_under(id: u32, v: Vec<(Hwnd, [i32; 4])>) {
    if let Ok(mut u) = UNDER.lock() {
        u.push((id, v));
        let n = u.len();
        if n > KEEP {
            u.drain(..n - KEEP);
        }
    }
}

/// The front window at screen point (x, y) among windows listed front first.
fn under_in(v: &[(Hwnd, [i32; 4])], x: i32, y: i32) -> Option<crate::marks::Under> {
    v.iter()
        .find(|(_, r)| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
        .map(|&(hwnd, frame)| crate::marks::Under { hwnd, frame })
}

/// Keeps a capture (the oldest go past KEEP) and returns it with its id.
pub fn keep(mut c: Capture) -> Capture {
    c.id = NEXT.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut k) = KEPT.lock() {
        k.push(c.clone());
        let n = k.len();
        if n > KEEP {
            k.drain(..n - KEEP);
        }
    }
    c
}

/// The pixels of the last few pictures, as sent (for `find` on a picture).
static PIXELS: Mutex<Vec<(u32, std::sync::Arc<Bitmap>)>> = Mutex::new(Vec::new());
/// Pixels kept for this many pictures (a 1280x720 picture is 3.7 MB).
const KEEP_PIXELS: usize = 3;

fn keep_pixels(id: u32, b: Bitmap) {
    if let Ok(mut k) = PIXELS.lock() {
        k.push((id, std::sync::Arc::new(b)));
        let n = k.len();
        if n > KEEP_PIXELS {
            k.drain(..n - KEEP_PIXELS);
        }
    }
}

/// `find` window cN, name QUERY: a dot, a colour blob, the shapes or a pixel's colour in the
/// picture, located in its own pixels (`spots`). A read: nothing is captured again.
pub fn find_in_picture(cap: &str, query: &str) -> Result<String, String> {
    let c = lookup(cap)?;
    let px = PIXELS
        .lock()
        .ok()
        .and_then(|k| k.iter().find(|(id, _)| *id == c.id).map(|(_, b)| b.clone()))
        .ok_or_else(|| {
            format!(
                "c{}'s pixels are no longer kept (only the last {KEEP_PIXELS} pictures): take a new picture",
                c.id
            )
        })?;
    let mut out = crate::spots::find(&px, &format!("c{}", c.id), query)?;
    out.push_str("(picture pixels: pass a centre as a gesture's ref; round it for a click)\n");
    Ok(out)
}

/// A screen point as a point on an identity "picture" of its display (picture pixel = screen
/// pixel), kept like a capture, so a `vN` or `sN` from the screen store is clicked or drawn on by
/// the picture path with all its fences. Returns the capture id and the point in it.
pub fn identity_point(x: i32, y: i32) -> Result<(String, i32, i32), String> {
    let mons = displays()?;
    let (i, r) = mons
        .iter()
        .enumerate()
        .find(|(_, r)| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
        .ok_or_else(|| format!("{x},{y} is on no display"))?;
    let cap = keep(Capture {
        id: 0,
        src: *r,
        w: (r[2] - r[0]) as u32,
        h: (r[3] - r[1]) as u32,
        display: i,
        hwnd: 0,
        frame: [0; 4],
        at: Instant::now(),
    });
    Ok((format!("c{}", cap.id), x - r[0], y - r[1]))
}

/// A kept capture by `cN`.
pub fn lookup(s: &str) -> Result<Capture, String> {
    let n = capture_ref(s).ok_or_else(|| format!("{s:?} is not a picture id cN"))?;
    KEPT.lock()
        .ok()
        .and_then(|k| k.iter().find(|c| c.id == n).cloned())
        .ok_or_else(|| format!("c{n} is no longer kept: take a new picture"))
}

/// The front window and the rects of its password fields.
type Passwords = Option<(Hwnd, Vec<[i32; 4]>)>;

/// One encoded picture for an MCP image block.
pub struct Pic {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// The MIME type of encoded picture bytes.
pub fn mime_of(b: &[u8]) -> &'static str {
    if b.starts_with(&[0xFF, 0xD8]) { "image/jpeg" } else { "image/png" }
}

/// Scale and encode: PNG when small or asked for (or when the caller cannot take JPEG), else JPEG.
pub fn encode(b: &Bitmap, side: u32, fmt: Fmt, jpeg_ok: bool) -> (Bitmap, Vec<u8>) {
    let pic = png::downscale(b, side);
    let small = pic.w as u64 * pic.h as u64 <= PNG_MAX_PIXELS;
    let jpeg = jpeg_ok && (fmt == Fmt::Jpeg || (fmt == Fmt::Auto && !small));
    let bytes = if jpeg {
        crate::extras::jpeg::encode(&pic, JPEG_QUALITY)
    } else {
        png::encode(&pic)
    };
    (pic, bytes)
}

/// Displays as `desk move` numbers them, physical pixels.
fn displays() -> Result<Vec<[i32; 4]>, String> {
    let r = skyclimb_winops::monitors();
    if r.value.is_empty() {
        return Err("no displays found".into());
    }
    Ok(r.value
        .iter()
        .map(|m| [m.bounds.left, m.bounds.top, m.bounds.right, m.bounds.bottom])
        .collect())
}

fn overlaps(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

impl Engine {
    /// `snapshot image`: pictures and one short line for each (`cN dN WxH`).
    pub fn pictures(&mut self, window: Option<&str>, image: &str, side: Option<u32>, jpeg_ok: bool) -> Result<(String, Vec<Pic>), String> {
        if !crate::extras::IMAGES.load(Ordering::Relaxed) {
            return Err("snapshot image is off in this engine (the user can start it with --images on)".into());
        }
        let (want, side2, fmt) = parse_image(image)?;
        let side = side.map(|n| n.clamp(MIN_SIDE, MAX_SIDE)).or(side2).unwrap_or_else(default_side);
        match want {
            Want::Screen(pick) => self.screens(window, pick, side, fmt, jpeg_ok),
            Want::Window | Want::El(_) => {
                let window = window.ok_or("window missing: a wN ref, or image screen")?;
                let what = match &want {
                    Want::El(r) => r.as_str(),
                    _ => "window",
                };
                let max = side | if jpeg_ok && fmt != Fmt::Png { JPEG_OK } else { 0 };
                let (cap, bytes, masked) = self.picture_of(window, what, max)?;
                let mut text = format!("c{} d{} {}x{}\n", cap.id, cap.display, cap.w, cap.h);
                if masked > 0 {
                    text.push_str(&format!("note: {masked} password field(s) masked\n"));
                }
                let mime = mime_of(&bytes);
                Ok((text, vec![Pic { bytes, mime }]))
            }
        }
    }

    /// Password fields of the front window when it is on one of `areas`: their rects, or why they
    /// cannot be known. None when the front window is elsewhere or is skyclimb's own.
    fn front_passwords(&mut self, areas: &[[i32; 4]]) -> Result<Passwords, String> {
        let fg = win32::foreground();
        if fg == 0 || win32::is_own_ui_window(fg) || win32::is_minimized(fg) {
            return Ok(None);
        }
        let Some(wr) = win32::window_rect(fg) else { return Ok(None) };
        if !areas.iter().any(|a| overlaps(*a, wr)) {
            return Ok(None);
        }
        let shared = self.worker.clone();
        let mut link = crate::link::lock(&shared)?;
        let acq = act::read(&mut link, fg, surfaces(fg, win32::window_pid(fg), None))
            .map_err(|e| format!("the front window could not be read ({e}), so its password fields cannot be masked: not captured"))?;
        if acq.partial {
            return Err("the front window was read only in part, so its password fields cannot be masked: not captured".into());
        }
        let mut v: Vec<[i32; 4]> = acq
            .nodes
            .iter()
            .filter(|n| n.password && !n.offscreen && n.rect[2] > n.rect[0] && n.rect[3] > n.rect[1])
            .map(|n| n.rect)
            .collect();
        v.sort_unstable();
        Ok(Some((fg, v)))
    }

    fn screens(&mut self, window: Option<&str>, pick: Pick, side: u32, fmt: Fmt, jpeg_ok: bool) -> Result<(String, Vec<Pic>), String> {
        let t0 = Instant::now();
        let mons = displays()?;
        let which: Vec<usize> = match pick {
            Pick::All => (0..mons.len()).collect(),
            Pick::Index(i) if i < mons.len() => vec![i],
            Pick::Index(i) => return Err(format!("no display {i}: there are {} (0 to {})", mons.len(), mons.len() - 1)),
            Pick::Auto => {
                // wN's display; "front": the front window's; else (or no such window) the pointer's.
                let h = match window.map(str::trim) {
                    Some("front") => Some(win32::foreground()).filter(|&h| h != 0),
                    Some(w) => self.session.win(w).ok().filter(|w| w.id.alive()).map(|w| w.id.hwnd),
                    None => None,
                };
                let of_window = h.and_then(win32::window_rect).and_then(|r| display_of(&mons, r));
                let at_pointer = || win32::cursor_pos().and_then(|(x, y)| display_at(&mons, x, y));
                vec![of_window.or_else(at_pointer).unwrap_or(0)]
            }
        };
        let areas: Vec<[i32; 4]> = which.iter().map(|&i| mons[i]).collect();
        // Password fields in the front window are painted over, and the picture is thrown away when
        // they moved while it was taken.
        let before = self.front_passwords(&areas)?;
        let mut shots = Vec::new();
        let mut capture_us = 0;
        for (&i, &r) in which.iter().zip(&areas) {
            let t = Instant::now();
            let mut b = crate::sys::capture::screen(r)?;
            capture_us += t.elapsed().as_micros() as u64;
            if png::uniform(&b) {
                let why = if win32::session_locked() {
                    "the session is locked"
                } else {
                    "the display showed nothing"
                };
                return Err(format!("capture came back blank ({why}); nothing sent"));
            }
            if let Some(pid) = test_only_pid() {
                keep_only_pid(&mut b, r, pid)?;
            }
            let mut masked = 0;
            for m in before.iter().flat_map(|(_, v)| v) {
                if png::mask(&mut b, [m[0] - r[0], m[1] - r[1], m[2] - r[0], m[3] - r[1]]) {
                    masked += 1;
                }
            }
            shots.push((i, r, b, masked));
        }
        let after = self.front_passwords(&areas)?;
        // The fields painted over must be the fields there after the capture.
        let fields = |p: &Passwords| p.as_ref().map(|x| x.1.clone()).unwrap_or_default();
        if fields(&before) != fields(&after) {
            return Err("a password field appeared or moved during the capture: not captured".into());
        }
        let t = Instant::now();
        let mut text = String::new();
        let mut pics = Vec::new();
        let mut caps_tokens = 0;
        for (i, r, b, masked) in shots {
            let wins = windows_on(r);
            let (pic, bytes) = encode(&b, side, fmt, jpeg_ok);
            caps_tokens += tokens(pic.w, pic.h) as u64;
            let cap = keep(Capture {
                id: 0,
                src: r,
                w: pic.w,
                h: pic.h,
                display: i,
                hwnd: 0,
                frame: [0; 4],
                at: Instant::now(),
            });
            keep_under(cap.id, wins);
            keep_pixels(cap.id, pic);
            text.push_str(&format!("c{} d{} {}x{}\n", cap.id, i, cap.w, cap.h));
            if masked > 0 {
                text.push_str(&format!("note: {masked} password field(s) masked\n"));
            }
            pics.push(Pic {
                mime: mime_of(&bytes),
                bytes,
            });
        }
        let encode_us = t.elapsed().as_micros() as u64;
        self.record(&[
            ("op", V::S("screen picture")),
            ("n", V::U(pics.len() as u64)),
            ("bytes", V::U(pics.iter().map(|p| p.bytes.len() as u64).sum())),
            ("tokens", V::U(caps_tokens)),
            ("capture_us", V::U(capture_us)),
            ("encode_us", V::U(encode_us)),
            ("us", V::U(t0.elapsed().as_micros() as u64)),
        ]);
        Ok((text, pics))
    }

    /// The worker's picture of a window or element, kept as a capture. Returns the bytes and how
    /// many password fields were masked.
    fn picture_of(&mut self, window: &str, what: &str, max: u32) -> Result<(Capture, Vec<u8>, u32), String> {
        // Always PNG from the worker, so `find` gets the exact pixels; a large picture is made a
        // JPEG here when the caller takes one (a JPEG cannot be read back for `find`).
        let (mut shot, target, crop, h) = self.window_shot(window, what, max & !JPEG_OK)?;
        let pixels = png::decode(&shot.png);
        if max & JPEG_OK != 0
            && let Some(b) = &pixels
            && b.w as u64 * b.h as u64 > PNG_MAX_PIXELS
        {
            shot.png = crate::extras::jpeg::encode(b, JPEG_QUALITY);
        }
        let wr = win32::window_rect(target).unwrap_or(crop);
        // The crop clipped to the window, as the worker clipped it.
        let src = [crop[0].max(wr[0]), crop[1].max(wr[1]), 0, 0];
        let src = [src[0], src[1], src[0] + shot.src_w as i32, src[1] + shot.src_h as i32];
        let display = displays().ok().and_then(|m| display_of(&m, src)).unwrap_or(0);
        let frame = win32::frame_bounds(h).or_else(|| win32::window_rect(h)).unwrap_or(wr);
        let cap = keep(Capture {
            id: 0,
            src,
            w: shot.w,
            h: shot.h,
            display,
            hwnd: h,
            frame,
            at: Instant::now(),
        });
        if let Some(b) = pixels {
            keep_pixels(cap.id, b);
        }
        Ok((cap, shot.png, shot.masked))
    }

    /// A click at picture point `at` ("x,y") of capture `cap`: the same path as a grid click (the
    /// element under the point is read, and the click goes through the batch's mouse path at that
    /// exact point: the owner rules, the approval gate, the hit check at button-down).
    pub fn click_picture(&mut self, cap: &str, at: &str, how: Option<&str>, approval: Option<String>) -> Result<String, String> {
        // A gesture in the value ("circle r200", "path ...", "hold 800", "x,y"): drawn, not clicked.
        if let Some(v) = how.filter(|v| gesture::is_gesture(v)) {
            return self.gesture_picture(cap, Some(at), v, approval);
        }
        crate::keys::ClickHow::parse(how)?;
        let c = lookup(cap)?;
        let age = c.at.elapsed();
        if age > CLICK_MAX_AGE {
            return Err(format!("refused: c{} is {} s old; take a new picture first", c.id, age.as_secs()));
        }
        let (x, y) = parse_point(at)?;
        let (mut sx, mut sy) = c.point(x, y)?;
        if c.hwnd != 0 {
            // A window picture: the window may have moved since; the point moves with it.
            if !win32::is_window(c.hwnd) {
                return Err(format!("refused: the window in c{} is gone; nothing was clicked", c.id));
            }
            if win32::is_minimized(c.hwnd) {
                return Err(format!("refused: the window in c{} is minimized; nothing was clicked", c.id));
            }
            let f = win32::frame_bounds(c.hwnd)
                .or_else(|| win32::window_rect(c.hwnd))
                .unwrap_or(c.frame);
            (sx, sy) = (sx + f[0] - c.frame[0], sy + f[1] - c.frame[1]);
        }
        let hit = self.point_xy(sx, sy)?;
        if c.hwnd != 0 && hit.top != c.hwnd && !crate::keys::bypass_on() {
            return Err("refused: that point is now over another window; nothing was clicked".into());
        }
        if hit.node.password {
            return Err("refused: that point is on a password field; nothing was clicked".into());
        }
        let mut step = serde_json::json!({"op": "click", "ref": format!("e{}", hit.r)});
        if let Some(v) = how.filter(|v| !v.trim().is_empty()) {
            step["value"] = serde_json::json!(v);
        }
        self.grid_point = Some((sx, sy));
        let r = self.batch(&format!("w{}", hit.wn), &[step], None, approval);
        // Never left for a later call.
        self.grid_point = None;
        r
    }
}

/// Marks given in a picture's pixels, placed for `Marks::add`: relative to the window's frame when
/// pictured (a window picture, so they follow it), else in screen pixels with the window that was
/// under them when the picture was taken (they follow that window and go with its page).
pub fn place_marks(c: &Capture, marks: &[serde_json::Value]) -> Result<Vec<Spec>, String> {
    let wins = UNDER
        .lock()
        .ok()
        .and_then(|u| u.iter().find(|(id, _)| *id == c.id).map(|x| x.1.clone()))
        .unwrap_or_default();
    place_marks_over(c, marks, &wins)
}

/// `place_marks` with the windows under a display picture given.
fn place_marks_over(c: &Capture, marks: &[serde_json::Value], wins: &[(Hwnd, [i32; 4])]) -> Result<Vec<Spec>, String> {
    let (dx, dy) = if c.hwnd != 0 { (c.frame[0], c.frame[1]) } else { (0, 0) };
    let mut out = Vec::new();
    for (i, v) in marks.iter().enumerate() {
        let at = |e: String| format!("mark {}: {e}", i + 1);
        let mut sp = crate::marks::parse_in(v, true).map_err(at)?;
        if let OnArg::Rect(r) = sp.on {
            let s = c
                .rect([r[0] as i64, r[1] as i64, (r[2] - r[0]) as i64, (r[3] - r[1]) as i64])
                .map_err(at)?;
            let s = [s[0] - dx, s[1] - dy, s[2] - dx, s[3] - dy];
            sp.on = if c.hwnd != 0 { OnArg::Rect(s) } else { OnArg::Screen(s) };
        }
        sp.line = sp.line.map(|[fx, fy, tx, ty]| {
            let (a, b) = (c.edge(fx as i64, fy as i64), c.edge(tx as i64, ty as i64));
            [a.0 - dx, a.1 - dy, b.0 - dx, b.1 - dy]
        });
        if let OnArg::Screen(s) = sp.on {
            // An arrow belongs to the window under its head.
            let (x, y) = match sp.line {
                Some([.., tx, ty]) => (tx, ty),
                None => ((s[0] + s[2]) / 2, (s[1] + s[3]) / 2),
            };
            sp.under = under_in(wins, x, y);
        }
        out.push(sp);
    }
    Ok(out)
}

/// "x,y" (or "x y") as whole picture pixels.
pub fn parse_point(s: &str) -> Result<(i64, i64), String> {
    let v: Vec<i64> = s
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.trim().parse::<f64>().map(|f| f.round() as i64))
        .collect::<Result<_, _>>()
        .map_err(|_| format!("{s:?}: a picture point is \"x,y\""))?;
    match v.as_slice() {
        [x, y] => Ok((*x, *y)),
        _ => Err(format!("{s:?}: a picture point is \"x,y\"")),
    }
}

impl Engine {
    /// The worker's capture of a window or one element of it, with the password checks of R3-18.
    /// Returns the shot, the window pictured, the crop rect and the main window.
    fn window_shot(&mut self, window: &str, what: &str, max: u32) -> Result<(crate::wire::Shot, Hwnd, [i32; 4], Hwnd), String> {
        let t0 = Instant::now();
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let (h, pid, wn) = (win.id.hwnd, win.id.pid, win.n);
        if crate::extras::NEVER.contains(&win32::class_name(h).as_str()) {
            return Err("the desktop and the taskbar are never captured as a window: use image screen".into());
        }
        if win32::is_minimized(h) {
            return Err(format!("w{wn} is minimized: nothing to capture"));
        }
        let shared = self.worker.clone();
        let mut link = crate::link::lock(&shared)?;
        let extra = surfaces(h, pid, None);
        let acq = act::read(&mut link, h, extra.clone())?;
        // Password fields are masked from this read; a partial read may have missed one.
        if acq.partial {
            return Err(format!(
                "w{wn} was read only in part, so every password field cannot be masked: not captured"
            ));
        }
        let (target, crop) = if what == "window" {
            (h, win32::window_rect(h).ok_or("window rect unavailable")?)
        } else {
            let r = crate::session::parse_ref(what).map_err(|_| format!("image: \"window\" or eN, not {what:?}"))?;
            let key = match win.refs.lookup(r) {
                crate::session::Lookup::Live(k) => k.clone(),
                crate::session::Lookup::Retired => return Err(format!("stale e{r}")),
                crate::session::Lookup::Unknown => return Err(format!("unknown e{r} in w{wn}: snapshot first")),
            };
            let n = act::find(&acq.nodes, &key).ok_or_else(|| format!("e{r} is not on screen now"))?;
            if n.password {
                return Err(format!("e{r} is a password field: not captured"));
            }
            if n.offscreen || n.rect[2] <= n.rect[0] || n.rect[3] <= n.rect[1] {
                return Err(format!("e{r} is scrolled out of view or has no size"));
            }
            let (cx, cy) = ((n.rect[0] + n.rect[2]) / 2, (n.rect[1] + n.rect[3]) / 2);
            // The main window or the popup of it that holds the element.
            let host = std::iter::once(h)
                .chain(extra.iter().copied())
                .rfind(|&w| win32::window_rect(w).is_some_and(|wr| crate::extras::inside(wr, cx, cy)))
                .unwrap_or(h);
            (host, n.rect)
        };
        // R3-18: a window that holds a protected control (a password field, anywhere in it) is never
        // captured, masked or not: masks placed from a read can miss a field that moves.
        if acq.nodes.iter().any(|n| n.password) {
            return Err(format!("w{wn} has a password field: not captured"));
        }
        let shot = match link.capture(target, crop, Vec::new(), max, JOB_TIMEOUT) {
            Ok(r) => r?,
            Err(e) => return Err(format!("{}{}", why_unanswered(&e, "capture"), respawn(&mut link))),
        };
        // A password field that appeared while the picture was taken throws it away.
        let after =
            act::read(&mut link, h, extra).map_err(|e| format!("w{wn} could not be read again after the capture ({e}): not captured"))?;
        if after.partial || after.nodes.iter().any(|n| n.password) {
            return Err(format!("w{wn} showed a password field during the capture: not captured"));
        }
        drop(link);
        self.record(&[
            ("op", V::S("picture")),
            ("bytes", V::U(shot.png.len() as u64)),
            ("w", V::U(shot.w as u64)),
            ("h", V::U(shot.h as u64)),
            ("capture_us", V::U(shot.capture_us)),
            ("encode_us", V::U(shot.encode_us)),
            ("us", V::U(t0.elapsed().as_micros() as u64)),
        ]);
        Ok((shot, target, crop, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(src: [i32; 4], w: u32, h: u32) -> Capture {
        Capture {
            id: 7,
            src,
            w,
            h,
            display: 0,
            hwnd: 0,
            frame: [0; 4],
            at: Instant::now(),
        }
    }

    /// Physical size of a 1920x1080 logical display at a scale.
    fn physical(pct: u32) -> (i32, i32) {
        ((1920 * pct / 100) as i32, (1080 * pct / 100) as i32)
    }

    #[test]
    fn fit_keeps_the_aspect_and_the_default_costs_about_1229_tokens() {
        assert_eq!(fit(2560, 1440, 1280), (1280, 720));
        assert_eq!(fit(1440, 2560, 1280), (720, 1280));
        assert_eq!(fit(800, 600, 1280), (800, 600));
        assert_eq!(fit(3840, 2160, 1568), (1568, 882));
        assert_eq!(tokens(1280, 720), 1229);
        assert_eq!(tokens(1568, 882), 1844);
        assert_eq!(tokens(1024, 576), 787);
    }

    #[test]
    fn displays_left_of_and_above_the_primary() {
        // Primary 2560x1440 at 150 %, one at 100 % to the left, one at 125 % above.
        let mons = [[0, 0, 2560, 1440], [-1920, 200, 0, 1280], [0, -1350, 2400, 0]];
        assert_eq!(display_at(&mons, -1, 300), Some(1));
        assert_eq!(display_at(&mons, 10, -10), Some(2));
        assert_eq!(display_at(&mons, 2559, 1439), Some(0));
        // In a gap (above the left display): the nearest one.
        assert_eq!(display_at(&mons, -500, 100), Some(1));
        // A window straddling two displays belongs to the one holding most of it.
        assert_eq!(display_of(&mons, [-300, 400, 1000, 900]), Some(0));
        assert_eq!(display_of(&mons, [-1500, 400, 100, 900]), Some(1));
    }

    #[test]
    fn picture_points_land_on_the_right_screen_pixels() {
        // The display left of the primary, 2560x1440 physical, pictured at 1280x720: two pixels a step.
        let c = cap([-2560, -200, 0, 1240], 1280, 720);
        assert_eq!(c.point(0, 0).unwrap(), (-2559, -199));
        assert_eq!(c.point(640, 360).unwrap(), (-1279, 521));
        assert_eq!(c.point(1279, 719).unwrap(), (-1, 1239));
        assert!(c.point(1280, 0).is_err() && c.point(-1, 5).is_err());
        assert_eq!(c.rect([100, 50, 20, 10]).unwrap(), [-2360, -100, -2320, -80]);
        // Clipped to the picture; nothing left is an error.
        assert_eq!(c.rect([1270, 700, 50, 50]).unwrap(), [-20, 1200, 0, 1240]);
        assert!(c.rect([1300, 10, 5, 5]).is_err());
    }

    #[test]
    fn mapping_at_100_125_and_150_percent_round_trips() {
        for pct in [100, 125, 150] {
            let (pw, ph) = physical(pct);
            for origin in [(0, 0), (-pw, 0), (0, -ph), (-pw, -ph / 3)] {
                let src = [origin.0, origin.1, origin.0 + pw, origin.1 + ph];
                let (w, h) = fit(pw as u32, ph as u32, DEFAULT_SIDE);
                let c = cap(src, w, h);
                let k = pw as f64 / w as f64;
                for (x, y) in [(0, 0), (w as i64 / 2, h as i64 / 3), (w as i64 - 1, h as i64 - 1), (17, 291)] {
                    let (sx, sy) = c.point(x, y).unwrap();
                    assert!(sx >= src[0] && sx < src[2] && sy >= src[1] && sy < src[3], "{pct}% {origin:?}");
                    // Back in the picture: the same pixel.
                    let (ix, iy) = c.image_point(sx, sy);
                    assert_eq!((ix.floor() as i64, iy.floor() as i64), (x, y), "{pct}% {origin:?} ({x},{y})");
                    // A screen point maps to the picture and back within one picture pixel's span.
                    let (bx, by) = c.point(ix.floor() as i64, iy.floor() as i64).unwrap();
                    assert!(((bx - sx).abs() as f64) < k + 1.0 && ((by - sy).abs() as f64) < k + 1.0);
                }
                // A rect's corners map with the same scale, and back.
                let r = c.rect([40, 30, 200, 100]).unwrap();
                assert_eq!(r[0], src[0] + (40.0 * k).round() as i32);
                assert_eq!(r[2] - r[0], ((240.0 * k).round() - (40.0 * k).round()) as i32);
                let (ix, iy) = c.image_point(r[0], r[1]);
                assert!((ix - 40.0).abs() < 0.5 && (iy - 30.0).abs() < 0.5, "{pct}%: {ix},{iy}");
            }
        }
    }

    #[test]
    fn image_words() {
        assert_eq!(parse_image("window").unwrap(), (Want::Window, None, Fmt::Auto));
        assert_eq!(parse_image("e12").unwrap().0, Want::El("e12".into()));
        assert_eq!(parse_image("screen").unwrap().0, Want::Screen(Pick::Auto));
        assert_eq!(parse_image("screen 1").unwrap().0, Want::Screen(Pick::Index(1)));
        assert_eq!(
            parse_image("screen all @1568").unwrap(),
            (Want::Screen(Pick::All), Some(1568), Fmt::Auto)
        );
        assert_eq!(parse_image("window png @9000").unwrap(), (Want::Window, Some(MAX_SIDE), Fmt::Png));
        assert_eq!(
            parse_image("display pointer jpeg").unwrap(),
            (Want::Screen(Pick::Auto), None, Fmt::Jpeg)
        );
        for bad in ["", "screenshot", "window 2", "e1 all", "screen @x"] {
            assert!(parse_image(bad).is_err(), "{bad}");
        }
        assert_eq!(capture_ref("c12"), Some(12));
        assert_eq!(capture_ref("w3"), None);
        assert_eq!(capture_ref("c0"), None);
        assert_eq!(parse_point("640, 360").unwrap(), (640, 360));
        assert_eq!(parse_point("12.6 4").unwrap(), (13, 4));
        assert!(parse_point("12").is_err() && parse_point("a,b").is_err());
    }

    #[test]
    fn marks_on_a_picture_land_where_the_picture_shows() {
        use serde_json::json;
        // A display at 150 % left of the primary, pictured at half size.
        let c = cap([-2880, 0, 0, 1620], 1280, 720);
        let k = 2880.0 / 1280.0;
        let v = place_marks(
            &c,
            &[
                json!({"kind":"circle","on":[100,200,40,40]}),
                json!({"kind":"marker","on":[640,360],"n":3}),
                json!({"kind":"arrow","from":[0,0],"to":[1280,720]}),
            ],
        )
        .unwrap();
        let r = |x: f64| (x * k).round() as i32;
        assert_eq!(v[0].on, OnArg::Screen([-2880 + r(100.0), r(200.0), -2880 + r(140.0), r(240.0)]));
        assert_eq!(v[0].life, crate::marks::Life::Hold);
        // A point: its marker sits on the pixel the click would use.
        let OnArg::Screen(m) = v[1].on else { panic!() };
        let (px, py) = c.point(640, 360).unwrap();
        assert!(
            ((m[0] + m[2]) / 2 - px).abs() <= 1 && ((m[1] + m[3]) / 2 - py).abs() <= 1,
            "{m:?} vs {px},{py}"
        );
        assert_eq!(v[2].line, Some([-2880, 0, 0, 1620]));
        // A window picture: relative to the frame as it was, so the marks follow the window.
        let mut w = cap([100, 50, 900, 650], 800, 600);
        (w.hwnd, w.frame) = (42, [107, 50, 893, 643]);
        let v = place_marks(&w, &[json!({"kind":"box","on":[10,20,30,40]})]).unwrap();
        assert_eq!(v[0].on, OnArg::Rect([110 - 107, 70 - 50, 140 - 107, 110 - 50]));
        // Outside the picture, refs and fields of window marks are refused.
        for bad in [
            json!({"kind":"box","on":[2000,10,5,5]}),
            json!({"kind":"box","on":"e3"}),
            json!({"kind":"circle","on":[1,2],"from":[0,0],"to":[1,1]}),
            json!({"kind":"arrow","from":[0,0]}),
        ] {
            assert!(place_marks(&c, std::slice::from_ref(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn display_picture_marks_bind_to_the_window_under_them() {
        use serde_json::json;
        let c = cap([0, 0, 1920, 1080], 1920, 1080);
        // Front first: a small window over a large one.
        let wins = [(11, [100, 100, 500, 400]), (22, [0, 0, 1920, 1040])];
        let v = place_marks_over(
            &c,
            &[
                json!({"kind":"circle","on":[200,200,20,20]}),
                json!({"kind":"box","on":[800,600,40,40]}),
                json!({"kind":"box","on":[10,1050,20,20]}),
                json!({"kind":"arrow","from":[900,900],"to":[300,300]}),
            ],
            &wins,
        )
        .unwrap();
        let u = |i: usize| v[i].under.map(|u| u.hwnd);
        assert_eq!((u(0), u(1), u(2), u(3)), (Some(11), Some(22), None, Some(11)));
        assert_eq!(v[0].under.unwrap().frame, [100, 100, 500, 400]);
        // A window picture needs none: its marks are relative to its frame already.
        let mut w = cap([100, 50, 900, 650], 800, 600);
        (w.hwnd, w.frame) = (42, [100, 50, 900, 650]);
        let v = place_marks_over(&w, &[json!({"kind":"box","on":[10,20,30,40]})], &wins).unwrap();
        assert_eq!(v[0].under, None);
    }

    #[test]
    fn only_the_last_few_captures_are_kept() {
        let first = keep(cap([0, 0, 10, 10], 10, 10));
        let mut last = first.clone();
        for _ in 0..KEEP {
            last = keep(cap([0, 0, 10, 10], 10, 10));
        }
        assert!(lookup(&format!("c{}", first.id)).is_err());
        assert_eq!(lookup(&format!("c{}", last.id)).unwrap().id, last.id);
        assert!(lookup("w1").is_err());
    }

    #[test]
    fn small_pictures_go_as_png_and_screens_as_jpeg() {
        let mut b = Bitmap::new(2560, 1440);
        for (i, p) in b.px.chunks_mut(4).enumerate() {
            let (x, y) = (i % 2560, i / 2560);
            p.copy_from_slice(&[(x / 10) as u8, (y / 6) as u8, ((x ^ y) & 0xFF) as u8, 255]);
        }
        // Best of five, each part on its own.
        let best = |f: &dyn Fn()| {
            (0..5)
                .map(|_| {
                    let t = Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .fold(f64::MAX, f64::min)
        };
        let scaled = png::downscale(&b, DEFAULT_SIDE);
        let scale_ms = best(&|| drop(png::downscale(&b, DEFAULT_SIDE)));
        let jpeg_ms = best(&|| drop(crate::extras::jpeg::encode(&scaled, JPEG_QUALITY)));
        let png_ms = best(&|| drop(png::encode(&scaled)));
        let (pic, bytes) = encode(&b, DEFAULT_SIDE, Fmt::Auto, true);
        println!(
            "2560x1440 to 1280x720: scale {scale_ms:.1} ms, JPEG {jpeg_ms:.1} ms ({} KB), PNG {png_ms:.1} ms ({} KB); about {} tokens",
            bytes.len() / 1024,
            png::encode(&scaled).len() / 1024,
            tokens(pic.w, pic.h)
        );
        assert_eq!((pic.w, pic.h), (1280, 720));
        assert_eq!(mime_of(&bytes), "image/jpeg");
        // The caller that cannot take JPEG gets PNG; a small picture is PNG anyway.
        assert_eq!(mime_of(&encode(&b, 400, Fmt::Auto, true).1), "image/png");
        assert_eq!(mime_of(&encode(&b, 1280, Fmt::Auto, false).1), "image/png");
        assert_eq!(mime_of(&encode(&b, 1280, Fmt::Png, true).1), "image/png");
    }
}
