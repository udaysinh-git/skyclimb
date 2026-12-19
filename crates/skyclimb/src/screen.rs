//! The live screen store (`skyclimb-perceive`) inside the engine: started once by `serve`, fed with
//! what the engine already reads from UI Automation (window lists and the reads behind every
//! outline), asked for a scene or a delta by the pop-up at the start of each spoken clause (`scene
//! <since>` on the control pipe), and resolving `vN` / `sN` ids to screen points for the picture
//! click path.
//!
//! Off with `SKYCLIMB_PERCEIVE=off` (the pop-up's "screen reading" setting). Memory only: scenes are
//! never logged, only their sizes and timings. Skyclimb's own windows are fed as masks, password
//! fields from UIA too; excluded apps lose their elements on feed (the crate's privacy rules).
//!
//! A test run (`SKYCLIMB_TEST_ONLY_PID`) feeds only that process's windows and captures only the
//! rectangle of its first window, so nothing else on the screen is read.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use skyclimb_perceive::{FeedEvent, Id, Perceiver, Rect, Settings, Store, Target, UiaElement, UiaWindow};

use crate::outline;
use crate::session::{Session, WinId};
use crate::sys::uia::Node;
use crate::sys::win32::{self, Hwnd};

struct Live {
    p: Arc<Mutex<Perceiver>>,
    svc: Mutex<Option<skyclimb_perceive::service::Service>>,
    settings: Settings,
    /// Only this process is fed and captured (test runs).
    only: Option<u32>,
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The windows last fed, for the reflex layer's scene.
static WINDOWS: Mutex<Vec<UiaWindow>> = Mutex::new(Vec::new());

/// The store's lock-free live layer (the reflex layer's sensors read it). None when the store is off.
pub fn live() -> Option<Arc<skyclimb_perceive::Live>> {
    let l = LIVE.get()?;
    Some(l.p.lock().ok()?.live())
}

/// Runs `f` on the store and the windows last fed. None when the store is off or busy for long.
pub fn with_store<R>(f: impl FnOnce(&Store, &[UiaWindow]) -> R) -> Option<R> {
    let l = LIVE.get()?;
    let w = WINDOWS.lock().ok()?.clone();
    let p = l.p.lock().ok()?;
    Some(f(&p.store, &w))
}

/// Window numbers above this are masks (skyclimb's own windows, and in a test run other apps'
/// windows in front of the test window); wN numbers stay far below.
const MASK_N: u32 = 0x8000_0000;

/// The window whose controls were read last: the one the agent works in. It stands in for the
/// foreground when the real foreground is not fed (a test run, the desktop, a skyclimb window).
static LAST_READ: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static DETECTOR_TRIED: AtomicBool = AtomicBool::new(false);
/// Windows with fewer UIA elements than this get the icon detector, when it is installed.
const FEW_ELEMENTS: usize = 12;

fn only_pid() -> Option<u32> {
    std::env::var("SKYCLIMB_TEST_ONLY_PID").ok().and_then(|v| v.trim().parse().ok())
}

/// Starts the store and its capture threads, unless the settings turn it off. Once per process.
pub fn start() {
    let settings = Settings::from_env();
    if !settings.enabled || LIVE.get().is_some() {
        return;
    }
    let mut p = Perceiver::new(Store::new(settings.clone()));
    if settings.ocr {
        p.set_ocr(skyclimb_perceive::ocr::WinOcr::new().ok().map(|o| Box::new(o) as _));
    }
    let only = only_pid();
    // A test run reads nothing until its windows are listed (`feed_windows` sets the allow-list).
    if only.is_some() {
        p.set_allow(Some(Vec::new()));
    }
    // Change-driven OCR of watched text regions, on the live layer's own thread.
    if settings.ocr {
        p.live()
            .set_text_reader(|| skyclimb_perceive::ocr::WinOcr::new().ok().map(|o| Box::new(o) as _));
    }
    let p = Arc::new(Mutex::new(p));
    // A test run starts capturing when its window is known (`scene`), limited to that window.
    let svc = if only.is_none() {
        Some(skyclimb_perceive::service::Service::start(p.clone(), Default::default()))
    } else {
        None
    };
    let _ = LIVE.set(Live {
        p,
        svc: Mutex::new(svc),
        settings,
        only,
    });
}

/// Stops the capture threads (joins them).
pub fn stop() {
    if let Some(l) = LIVE.get()
        && let Ok(mut s) = l.svc.lock()
        && let Some(svc) = s.take()
    {
        svc.stop();
    }
}

fn rect(r: [i32; 4]) -> Rect {
    Rect::ltrb(r[0], r[1], r[2], r[3])
}

fn feed(ev: FeedEvent) {
    if let Some(l) = LIVE.get()
        && let Ok(mut p) = l.p.lock()
    {
        p.feed(ev);
    }
}

/// A read of window `win` with the refs the engine just assigned: the elements behind the outline.
pub fn feed_read(win: u32, hwnd: Hwnd, lines: &[outline::Line], refs: &[u64], nodes: &[Node], complete: bool) {
    let Some(l) = LIVE.get() else { return };
    if l.only.is_some_and(|p| p != win32::window_pid(hwnd)) {
        return;
    }
    LAST_READ.store(hwnd, std::sync::atomic::Ordering::Relaxed);
    // A test run captures once its window is first read, limited to that window.
    if l.only.is_some() {
        start_limited(hwnd);
    }
    let mut elements = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let (Some(&r), Some(n)) = (refs.get(i), nodes.get(line.node)) else {
            continue;
        };
        elements.push(UiaElement {
            r,
            parent: line.parent.and_then(|p| refs.get(p).copied()),
            role: outline::role(n.control_type).to_string(),
            name: n.name.clone(),
            value: if n.password { None } else { n.value.clone() },
            rect: rect(line.rect),
            password: n.password,
            enabled: n.enabled,
            focused: n.focused,
            toggle: n.toggle.map(|t| t.clamp(0, 2) as u8),
            selected: n.selected,
            expanded: n.expand.map(|e| e != 0),
            offscreen: n.offscreen,
        });
    }
    let canvas = win32::window_rect(hwnd).and_then(|wr| canvas_of(&elements, rect(wr)));
    feed(FeedEvent::Elements { win, elements, complete });
    if complete {
        feed(FeedEvent::Canvas { win, rect: canvas });
    }
}

/// A canvas in a read: a `custom`, `image` or `pane` element with no children in the read and no
/// text of its own, larger than half the window (a game, a drawing surface, a remote screen).
/// Sprites are then tracked there and text in it is read as HUD text.
fn canvas_of(elements: &[UiaElement], window: Rect) -> Option<Rect> {
    let half = (window.w as i64 * window.h as i64) / 2;
    elements
        .iter()
        .filter(|e| matches!(e.role.as_str(), "custom" | "image" | "pane" | "document"))
        .filter(|e| e.value.as_deref().is_none_or(str::is_empty))
        .filter(|e| !elements.iter().any(|c| c.parent == Some(e.r)))
        .filter(|e| e.rect.w as i64 * e.rect.h as i64 > half)
        .max_by_key(|e| e.rect.w as i64 * e.rect.h as i64)
        .map(|e| e.rect)
}

/// The top-level windows (front first) with their wN numbers, and the foreground. Skyclimb's own
/// windows go in as masks; a test run feeds only its own process.
pub fn feed_windows(session: &mut Session) -> Option<(u32, Hwnd)> {
    let l = LIVE.get()?;
    let fg = win32::foreground();
    let mut list = Vec::new();
    let mut front = None;
    let all = win32::top_level_windows();
    // A test run: the z of its backmost window. Other windows in front of it go in as masks, so
    // what they show over the test window is never read.
    let test_back = l.only.and_then(|p| all.iter().rposition(|&h| win32::window_pid(h) == p));
    // Masks get numbers of their own (the store keys windows by number) that no wN uses.
    let mut mask_n = MASK_N;
    for (z, &h) in all.iter().enumerate() {
        let w = win32::info(h);
        if !w.visible || w.cloaked {
            continue;
        }
        let mut own = w.own_ui();
        if !own && l.only.is_some_and(|p| p != w.pid) {
            if test_back.is_none_or(|b| z > b) {
                continue;
            }
            own = true;
        }
        if !own && (!w.is_app_window() || w.title_len == 0) {
            continue;
        }
        let Some(r) = win32::frame_bounds(h).or_else(|| win32::window_rect(h)) else {
            continue;
        };
        let n = if own {
            mask_n += 1;
            mask_n
        } else {
            session.register(WinId::of(h))
        };
        if h == fg && !own {
            front = Some((n, h));
        }
        list.push(UiaWindow {
            n,
            hwnd: h,
            pid: w.pid,
            title: if own { String::new() } else { win32::title(h) },
            app: if own {
                String::new()
            } else {
                win32::app_process(&w).to_lowercase()
            },
            rect: rect(r),
            own,
            z: z as u32,
            minimized: win32::is_minimized(h),
        });
    }
    // When the foreground is none of them (a test run, the desktop, a skyclimb window), the
    // window read last stands in, else the frontmost window fed.
    if front.is_none() {
        let last = LAST_READ.load(std::sync::atomic::Ordering::Relaxed);
        front = list
            .iter()
            .find(|w| !w.own && w.hwnd == last)
            .or_else(|| list.iter().find(|w| !w.own && !w.minimized))
            .map(|w| (w.n, w.hwnd));
    }
    if let Ok(mut w) = WINDOWS.lock() {
        *w = list.clone();
    }
    // A test run: only the test process's windows are ever read, and only where no other window
    // covers them (the store masks everything else, the owner's windows included).
    let allow: Option<Vec<u32>> = l.only.map(|_| list.iter().filter(|w| !w.own).map(|w| w.n).collect());
    feed(FeedEvent::Windows(list));
    if let Some(allow) = allow
        && let Ok(mut p) = l.p.lock()
    {
        p.set_allow(Some(allow));
    }
    if let Some((n, _)) = front {
        feed(FeedEvent::Foreground(n));
    }
    front
}

/// The test run's capture, limited to its window, once that window is known.
fn start_limited(h: Hwnd) {
    let Some(l) = LIVE.get() else { return };
    let Ok(mut s) = l.svc.lock() else { return };
    if s.is_some() {
        return;
    }
    // The visible frame: the window rect's invisible resize borders show what is behind it.
    if let Some(r) = win32::frame_bounds(h).or_else(|| win32::window_rect(h)) {
        let opts = skyclimb_perceive::service::Options {
            limit: Some(rect(r)),
            ..Default::default()
        };
        *s = Some(skyclimb_perceive::service::Service::start(l.p.clone(), opts));
    }
}

/// Loads the icon detector once, in the background, when it is installed and a window with few
/// UIA elements is looked at.
fn maybe_detector(elements: usize) {
    let Some(l) = LIVE.get() else { return };
    if !l.settings.detector || elements >= FEW_ELEMENTS || DETECTOR_TRIED.swap(true, Ordering::SeqCst) {
        return;
    }
    if skyclimb_perceive::models::best().is_none() {
        return;
    }
    let p = l.p.clone();
    let _ = std::thread::Builder::new().name("perceive-detector".into()).spawn(move || {
        if let Ok(det) = skyclimb_perceive::load_detector(4)
            && let Ok(mut p) = p.lock()
        {
            p.set_detector(Some(det));
        }
    });
}

/// UIA elements the store holds for window `n`.
fn uia_count(n: u32) -> usize {
    let Some(l) = LIVE.get() else { return 0 };
    let Ok(p) = l.p.lock() else { return 0 };
    p.store.elements().filter(|e| e.win == n && matches!(e.id, Id::E { .. })).count()
}

/// The scene text for the pop-up: `seq N` on the first line, then the store's block. `since` 0 (or a
/// seq no longer kept) gives a first look at the foreground window; anything else what changed.
pub fn scene_text(since: u64) -> (String, usize, bool) {
    let Some(l) = LIVE.get() else {
        return ("seq 0\n<screen off>\n</screen>\n".into(), 0, true);
    };
    let Ok(mut p) = l.p.lock() else {
        return ("seq 0\n<screen off>\n</screen>\n".into(), 0, true);
    };
    let r = if since == 0 {
        p.store.scene(Target::Foreground, 0)
    } else {
        p.store.delta(since, 0)
    };
    (format!("seq {}\n{}\n", r.seq, r.text.trim_end()), r.tokens, r.empty)
}

/// Before a scene: the windows list, and a read of the foreground window when the store has none
/// of its elements yet (one outline read, as `snapshot` does; its refs are the model's). Returns the
/// foreground wN.
pub fn prepare(e: &mut crate::act::Engine) -> Option<u32> {
    LIVE.get()?;
    let (n, h) = feed_windows(&mut e.session)?;
    if LIVE.get().is_some_and(|l| l.only.is_some()) {
        start_limited(h);
    }
    let have = uia_count(n);
    if have == 0 {
        // The snapshot feeds the store on its way (act.rs); its text is not needed here.
        let _ = e.snapshot(&format!("w{n}"));
    }
    maybe_detector(uia_count(n));
    Some(n)
}

/// `vN` or `sN`: the element's centre in screen pixels, while the store holds it.
pub fn point_of(id: &str) -> Option<Result<(i32, i32), String>> {
    let id = id.trim();
    let (kind, rest) = id.split_at_checked(1)?;
    let n: u32 = rest.parse().ok()?;
    let id = match kind {
        "v" => Id::V(n),
        "s" => Id::S(n),
        _ => return None,
    };
    let Some(l) = LIVE.get() else {
        return Some(Err("the screen store is off: snapshot the window and use eN refs".into()));
    };
    let p = match l.p.lock() {
        Ok(p) => p,
        Err(_) => return Some(Err("the screen store is unavailable".into())),
    };
    Some(match p.store.get(&id) {
        Some(e) => Ok(e.rect.center()),
        None => Err(format!("{} is gone from the screen", id.label())),
    })
}

/// Working set of this process, MB, and whether the detector is loaded (for the memory report).
pub fn memory() -> (f64, bool) {
    let m = skyclimb_perceive::sysinfo::mem();
    let det = LIVE.get().and_then(|l| l.p.lock().ok().map(|p| p.has_detector())).unwrap_or(false);
    (m.working_set as f64 / 1_048_576.0, det)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(r: u64, parent: Option<u64>, role: &str, rect: Rect) -> UiaElement {
        UiaElement {
            r,
            parent,
            role: role.into(),
            name: String::new(),
            value: None,
            rect,
            password: false,
            enabled: true,
            focused: false,
            toggle: None,
            selected: false,
            expanded: None,
            offscreen: false,
        }
    }

    #[test]
    fn a_big_empty_custom_element_is_a_canvas() {
        let win = Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 600,
        };
        let big = Rect {
            x: 0,
            y: 40,
            w: 800,
            h: 560,
        };
        let small = Rect { x: 0, y: 0, w: 100, h: 30 };
        let game = vec![
            el(1, None, "window", win),
            el(2, Some(1), "custom", big),
            el(3, Some(1), "button", small),
        ];
        assert_eq!(canvas_of(&game, win), Some(big));
        // With controls inside it is an ordinary pane.
        let mut form = game.clone();
        form.push(el(4, Some(2), "edit", small));
        assert_eq!(canvas_of(&form, win), None);
        // Small custom parts are not canvases.
        assert_eq!(canvas_of(&[el(2, None, "custom", small)], win), None);
    }
}
