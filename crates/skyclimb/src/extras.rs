//! Pointing ("this", "that"), pictures of one window or element, and notes: the engine side of
//! `find at:"cursor"`, `snapshot image`, `note` and the control pipe's `point`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Instant;

use serde_json::json;

use crate::act::{self, Engine, JOB_TIMEOUT, respawn, surfaces, why_unanswered};
use crate::log::V;
use crate::marks::{self, Resolved};
use crate::notes;
use crate::outline::{self, Key, line_of, quote, role};
use crate::png;
use crate::session::{Lookup, WinId, parse_ref};
use crate::sys::uia::Node;
use crate::sys::win32::{self, Hwnd};
use crate::wire::Shot;

/// `--images on`: `snapshot image` works. Off by default (R3-18): a picture can hold whatever the
/// window shows.
pub static IMAGES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Longest side of a picture sent to the agent.
pub const MAX_SIDE: u32 = 1024;

/// Windows that are the desktop or the taskbar: never pictured.
const NEVER: &[&str] = &["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// What the pointer is on.
pub struct Hit {
    pub wn: u32,
    pub top: Hwnd,
    pub r: u64,
    pub key: Key,
    pub node: Node,
    /// `find` result: window, element, ancestors.
    pub text: String,
    /// Pipe reply: the same on one line.
    pub line: String,
}

/// Capture, crop, mask, scale and encode (runs where UI Automation runs: the worker).
pub fn shot(h: Hwnd, crop: [i32; 4], masks: &[[i32; 4]], max_side: u32) -> Result<Shot, String> {
    let t = Instant::now();
    let (wr, full) = crate::sys::capture::window(h)?;
    let capture_us = t.elapsed().as_micros() as u64;
    if png::uniform(&full) {
        let why = if win32::session_locked() {
            "the session is locked"
        } else {
            "the window drew nothing"
        };
        return Err(format!("capture came back blank ({why}); nothing sent"));
    }
    let t = Instant::now();
    let rel = |r: [i32; 4]| [r[0] - wr[0], r[1] - wr[1], r[2] - wr[0], r[3] - wr[1]];
    let c = rel(crop);
    let mut pic = png::crop(&full, c).ok_or("the element is outside its window")?;
    drop(full);
    let mut masked = 0;
    for m in masks {
        let r = rel(*m);
        if png::mask(&mut pic, [r[0] - c[0], r[1] - c[1], r[2] - c[0], r[3] - c[1]]) {
            masked += 1;
        }
    }
    let (src_w, src_h) = (pic.w, pic.h);
    let pic = png::downscale(&pic, max_side);
    let data = png::encode(&pic);
    Ok(Shot {
        w: pic.w,
        h: pic.h,
        src_w,
        src_h,
        png: data,
        masked,
        capture_us,
        encode_us: t.elapsed().as_micros() as u64,
    })
}

fn inside(r: [i32; 4], x: i32, y: i32) -> bool {
    x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
}

/// `role "name"` for an ancestor line.
fn short(n: &Node) -> String {
    if n.name.trim().is_empty() {
        role(n.control_type).to_string()
    } else {
        format!("{} {}", role(n.control_type), outline::quote_max(&n.name, 40))
    }
}

impl Engine {
    /// The element under the user's pointer at wall-clock `at_ms` (now when None), registered in the
    /// session with a ref. Ancestors get refs too.
    pub fn point(&mut self, at_ms: Option<u64>) -> Result<Hit, String> {
        let (x, y) = self.cursor.at(at_ms)?;
        self.point_xy(x, y)
    }

    /// The element at screen point (`x`, `y`), registered like `point` (the grid's point).
    pub fn point_xy(&mut self, x: i32, y: i32) -> Result<Hit, String> {
        let t = Instant::now();
        let test_pid = self.cursor.test_pid();
        if let Some(pid) = test_pid {
            // Test points resolve only inside windows of the test process.
            let inside_test = win32::top_level_windows()
                .into_iter()
                .any(|w| win32::window_pid(w) == pid && win32::info(w).visible && win32::window_rect(w).is_some_and(|r| inside(r, x, y)));
            if !inside_test {
                return Err("the test point is not over the test window".into());
            }
        }
        let shared = self.worker.clone();
        let mut link = crate::link::lock(&shared)?;
        let p = match link.element_at(x, y, std::process::id(), test_pid.unwrap_or(0), JOB_TIMEOUT) {
            Ok(r) => r?,
            Err(e) => return Err(format!("{}{}", why_unanswered(&e, "element from point"), respawn(&mut link))),
        };
        drop(link);
        if p.chain.is_empty() || p.top == 0 {
            return Err("nothing under the pointer".into());
        }
        if test_pid.is_some() && p.searched {
            eprintln!("skyclimb: test point resolved by searching the test window (hit testing found another window or the overlay)");
        }
        let wn = self.session.register(WinId::of(p.top));
        let win = self.session.win(&format!("w{wn}"))?;
        let lines: Vec<outline::Line> = p.chain.iter().map(line_of).collect();
        let (refs, _) = win.refs.assign(&lines, false);
        let node = p.chain[0].clone();
        let key = lines[0].key.clone();
        let title = win32::title(p.top);
        let process = win32::app_process(&win32::info(p.top));
        let mut text = format!("w{wn} {} {process}\ne{} {}\n", quote(&title), refs[0], lines[0].shown);
        let chain: Vec<String> = p.chain[1..]
            .iter()
            .zip(&refs[1..])
            .map(|(n, r)| format!("e{r} {}", short(n)))
            .collect();
        if !chain.is_empty() {
            let _ = writeln!(text, "in {}", chain.join(" < "));
        }
        let mut line = format!("w{wn} e{} {}", refs[0], short(&node));
        if node.password {
            line.push_str(" [password]");
        }
        if !chain.is_empty() {
            let _ = write!(line, " in {}", chain.join(" < "));
        }
        let us = t.elapsed().as_micros() as u64;
        self.record(&[("op", V::S("point")), ("chain", V::U(p.chain.len() as u64)), ("us", V::U(us))]);
        Ok(Hit {
            wn,
            top: p.top,
            r: refs[0],
            key,
            node,
            text,
            line,
        })
    }

    /// The pointer's element as a ref in `window`, for `act`/`batch` targets.
    pub fn cursor_ref(&mut self, window: &str) -> Result<u64, String> {
        let wn = self.session.win(window)?.n;
        let hit = self.point(None)?;
        if hit.wn != wn {
            return Err(format!(
                "the pointer is on w{} e{} {}, not in {window}",
                hit.wn,
                hit.r,
                short(&hit.node)
            ));
        }
        Ok(hit.r)
    }

    /// Pipe `point <ms>`: one line, and a brief ring on the element (none on a password field).
    pub fn point_flash(&mut self, at_ms: Option<u64>) -> Result<String, String> {
        let hit = self.point(at_ms)?;
        if !hit.node.password
            && let Ok(spec) = marks::parse(&json!({"kind":"ring","on":format!("e{}", hit.r),"life":"flash"}))
        {
            let refs: HashMap<Key, u64> = self.session.win(&format!("w{}", hit.wn))?.refs.key_map();
            let res = Resolved {
                r: hit.r,
                key: hit.key.clone(),
                node: hit.node.clone(),
                segs: None,
                links: Vec::new(),
            };
            let ov = self.pointer.annotations();
            let _ = self.marks.add(ov, hit.top, vec![(spec, Some(res))], refs);
        }
        Ok(hit.line)
    }

    /// `snapshot image`: a PNG of the window or of one element of it, and a line about it.
    pub fn picture(&mut self, window: &str, what: &str) -> Result<(String, Vec<u8>), String> {
        let t0 = Instant::now();
        if !IMAGES.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("snapshot image is off in this engine (the user can start it with --images on)".into());
        }
        let win = self.session.win(window)?;
        if !win.id.alive() {
            return Err(format!("w{} is gone", win.n));
        }
        let (h, pid, wn) = (win.id.hwnd, win.id.pid, win.n);
        if NEVER.contains(&win32::class_name(h).as_str()) {
            return Err("the desktop and the taskbar are never captured".into());
        }
        if win32::is_minimized(h) {
            return Err(format!("w{wn} is minimized: nothing to capture"));
        }
        let what = what.trim();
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
            let r = parse_ref(what).map_err(|_| format!("image: \"window\" or eN, not {what:?}"))?;
            let key = match win.refs.lookup(r) {
                Lookup::Live(k) => k.clone(),
                Lookup::Retired => return Err(format!("stale e{r}")),
                Lookup::Unknown => return Err(format!("unknown e{r} in w{wn}: snapshot first")),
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
                .rfind(|&w| win32::window_rect(w).is_some_and(|wr| inside(wr, cx, cy)))
                .unwrap_or(h);
            (host, n.rect)
        };
        // R3-18: a window that holds a protected control (a password field, anywhere in it) is never
        // captured, masked or not: masks placed from a read can miss a field that moves.
        if acq.nodes.iter().any(|n| n.password) {
            return Err(format!("w{wn} has a password field: not captured"));
        }
        let shot = match link.capture(target, crop, Vec::new(), MAX_SIDE, JOB_TIMEOUT) {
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
        let kb = shot.png.len().div_ceil(1024);
        let mut text = format!(
            "w{wn} {what} image {}x{} png {kb} KB, capture {} ms, encode {} ms",
            shot.w,
            shot.h,
            shot.capture_us / 1000,
            shot.encode_us / 1000
        );
        if (shot.w, shot.h) != (shot.src_w, shot.src_h) {
            let _ = write!(text, ", scaled from {}x{}", shot.src_w, shot.src_h);
        }
        text.push('\n');
        if shot.masked > 0 {
            let _ = writeln!(text, "note: {} password field(s) masked", shot.masked);
        }
        self.record(&[
            ("op", V::S("picture")),
            ("bytes", V::U(shot.png.len() as u64)),
            ("w", V::U(shot.w as u64)),
            ("h", V::U(shot.h as u64)),
            ("capture_us", V::U(shot.capture_us)),
            ("encode_us", V::U(shot.encode_us)),
            ("us", V::U(t0.elapsed().as_micros() as u64)),
        ]);
        Ok((text, shot.png))
    }

    /// The notes file for `app`: "global" (or none), or the app of window wN.
    fn note_key(&mut self, app: Option<&str>) -> Result<String, String> {
        match app.map(str::trim) {
            None | Some("") | Some("global") => Ok(notes::GLOBAL.into()),
            Some(w) => {
                let win = self.session.win(w)?;
                let h = win.id.hwnd;
                Ok(notes::app_key(&win32::process_name(win.id.pid), &win32::class_name(h)))
            }
        }
    }

    /// `note`: read, add or remove saved notes.
    pub fn note(&mut self, op: &str, app: Option<&str>, text: Option<&str>) -> Result<String, String> {
        let t = Instant::now();
        let key = self.note_key(app)?;
        let out = match op {
            "read" => Ok(notes::show(&key)),
            "add" => notes::add(&key, text.ok_or("text missing: the note to keep")?),
            "remove" => notes::remove(&key, text.ok_or("text missing: the note number or words in it")?),
            o => Err(format!("unknown op {o:?} (read, add, remove)")),
        }?;
        self.record(&[("op", V::S("note")), ("us", V::U(t.elapsed().as_micros() as u64))]);
        Ok(out)
    }

    /// The `notes:` lines a snapshot of wN ends with (empty when its app has none). Only with
    /// `--notes on`: by default saved notes are read only when the model asks for them.
    pub fn notes_tail(&mut self, window: &str) -> String {
        if !notes::AUTO.load(std::sync::atomic::Ordering::Relaxed) {
            return String::new();
        }
        match self.note_key(Some(window)) {
            Ok(k) => notes::tail(&k),
            Err(_) => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_off_unless_asked() {
        // R3-18: `snapshot image` needs --images on.
        assert!(!IMAGES.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn shapes() {
        assert!(inside([0, 0, 10, 10], 0, 9));
        assert!(!inside([0, 0, 10, 10], 10, 5));
        let n = Node {
            control_type: 50000,
            name: "Confirm".into(),
            ..Default::default()
        };
        assert_eq!(short(&n), "button \"Confirm\"");
    }
}
