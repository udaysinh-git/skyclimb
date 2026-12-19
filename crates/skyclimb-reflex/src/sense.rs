//! Sensors: what a program can read. The runtime only talks to the [`Sensors`] trait. One
//! implementation, [`SceneSensors`], reads a [`Scene`] snapshot (windows, UIA elements, OCR text,
//! pixels or sprite boxes, pointer, keys, user activity) that someone else fills: the simulator
//! from its scripted world, the engine from the screen store (see INTEGRATION.md).

use crate::lang::ElemRef;
use crate::value::{Frame, Rect, Thing};
use std::sync::{Arc, Mutex};

/// A window as the engine identifies it (the glue chooses: an HWND as an integer works).
pub type WinKey = i64;

/// Where a program senses and acts.
#[derive(Clone, Debug, PartialEq)]
pub struct Scope {
    /// The window it was armed for. None: the whole desktop (tests only; the engine always sets one).
    pub window: Option<WinKey>,
    /// How the model names that window (`w3`, `c2`), for messages.
    pub label: String,
    /// Model coordinates to screen pixels.
    pub frame: Frame,
    /// A part of the window (screen pixels), when the program narrows it with `program in ...`.
    pub region: Option<Rect>,
}

impl Scope {
    pub fn window(key: WinKey, label: &str, frame: Frame) -> Scope {
        Scope {
            window: Some(key),
            label: label.to_string(),
            frame,
            region: None,
        }
    }
}

/// The armed window right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopeState {
    pub alive: bool,
    /// In the foreground (keyboard and pointer input reach it).
    pub front: bool,
    /// One of skyclimb's own windows: never sensed or acted on.
    pub own: bool,
    /// Screen pixels.
    pub rect: Rect,
}

/// Which sensor families a source can serve. A program that needs one that is missing is
/// refused at arm with a message that says so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    /// Elements by ref or name, values, enabled, dialogs.
    pub uia: bool,
    /// Colour blobs, things in a region, pixel change.
    pub pixels: bool,
    /// Text read in a region.
    pub ocr: bool,
    /// Keys the user holds.
    pub keys: bool,
    /// Physical user input times (for pause on takeover).
    pub user: bool,
}

impl Caps {
    pub const ALL: Caps = Caps {
        uia: true,
        pixels: true,
        ocr: true,
        keys: true,
        user: true,
    };
}

pub trait Sensors: Send {
    fn caps(&self) -> Caps;
    /// Called once per runtime tick before any program reads.
    fn begin(&mut self, _now_us: u64) {}
    /// Capture time of what the sensors show now (moves when a new frame or event arrives).
    fn frame_us(&self) -> u64;
    fn scope(&mut self, s: &Scope) -> ScopeState;
    /// An element of the scope window (or a dialog of its app). Password fields come back with
    /// `password` set and no value.
    fn element(&mut self, s: &Scope, q: &ElemRef) -> Option<Thing>;
    /// A window or dialog of the scope's app whose title contains `title` (any case).
    fn dialog(&mut self, s: &Scope, title: &str) -> Option<Thing>;
    /// Text read inside `r` (screen pixels), top to bottom, left to right.
    fn text_in(&mut self, s: &Scope, r: Rect) -> Option<String>;
    /// Connected blobs of `color` (each channel within `tol`) inside `r`, at least `min` pixels.
    fn blobs(&mut self, s: &Scope, color: u32, tol: u32, r: Rect, min: u32) -> Vec<Thing>;
    /// Elements and blobs whose centre is inside `r`.
    fn things_in(&mut self, s: &Scope, r: Rect) -> Vec<Thing>;
    /// Pixels of `r` (0xAARRGGBB, row by row), for change detection.
    fn pixels(&mut self, s: &Scope, r: Rect) -> Option<Vec<u32>>;
    fn pointer(&mut self) -> Option<(i32, i32)>;
    fn key_down(&mut self, key: &str) -> Option<bool>;
    /// Milliseconds since the user last touched keyboard, mouse or touch (skyclimb's own input
    /// excluded). None: unknown.
    fn user_input_ago_ms(&mut self) -> Option<u64>;
    /// Local wall clock: hour, minute, second.
    fn clock(&mut self) -> (u32, u32, u32);
    /// The newest capture of `r` (screen pixels) for a program that reads whole frames itself.
    /// None where the source has no frames.
    fn frame(&mut self, _s: &Scope, _r: Rect) -> Option<RegionFrame> {
        None
    }
}

/// One capture of a watched rectangle.
#[derive(Clone, Debug)]
pub struct RegionFrame {
    /// 0xRRGGBB, row by row.
    pub px: Arc<Vec<u32>>,
    pub w: i32,
    pub h: i32,
    /// Capture time on the screen store's clock.
    pub capture_us: u64,
    /// Moves with each frame whose pixels changed.
    pub changes: u64,
}

// ------------------------------------------------------------------------------------------------
// A snapshot-based source

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub key: WinKey,
    /// Process id: dialogs of the same app count as part of the scope.
    pub pid: u32,
    pub title: String,
    pub rect: Rect,
    pub own: bool,
    pub front: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    pub win: WinKey,
    /// The engine's ref (`eN`).
    pub r: u64,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub rect: Rect,
    pub enabled: bool,
    pub focused: bool,
    pub checked: bool,
    pub password: bool,
}

/// A coloured box: a sprite the screen store tracks, or a stand-in for pixels in the simulator.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sprite {
    pub color: u32,
    pub rect: Rect,
    /// Pixels per second, when the source tracks it (0 otherwise).
    pub vel: (f64, f64),
}

/// A CPU copy of part of the screen, 0xAARRGGBB (the byte order DXGI gives).
#[derive(Clone, Debug, PartialEq)]
pub struct Pixels {
    /// Screen position of pixel (0, 0).
    pub origin: (i32, i32),
    pub w: i32,
    pub h: i32,
    pub px: Arc<Vec<u32>>,
}

impl Pixels {
    pub fn bounds(&self) -> Rect {
        Rect::new(self.origin.0, self.origin.1, self.w, self.h)
    }

    pub fn at(&self, x: i32, y: i32) -> u32 {
        self.px[((y - self.origin.1) * self.w + (x - self.origin.0)) as usize]
    }
}

/// Everything a source knows at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub caps: Caps,
    /// Capture time, microseconds on the runtime's clock.
    pub frame_us: u64,
    pub windows: Vec<Window>,
    pub elements: Vec<Element>,
    /// Text read in boxes (OCR, or UIA text elements), screen pixels.
    pub texts: Vec<(Rect, String)>,
    pub sprites: Vec<Sprite>,
    pub pixels: Option<Pixels>,
    pub pointer: Option<(i32, i32)>,
    /// Keys the user holds, lower case names (`space`, `right`).
    pub keys_down: Vec<String>,
    /// When the user last gave real input, microseconds on the runtime's clock.
    pub user_input_us: Option<u64>,
    /// Local clock at capture.
    pub clock: (u32, u32, u32),
}

impl Scene {
    /// Same content, capture time aside (for event-driven wake).
    pub fn same_content(&self, o: &Scene) -> bool {
        self.windows == o.windows
            && self.elements == o.elements
            && self.texts == o.texts
            && self.sprites == o.sprites
            && self.pixels == o.pixels
            && self.pointer == o.pointer
            && self.keys_down == o.keys_down
            && self.user_input_us == o.user_input_us
    }
}

const ROLE_ALIASES: &[(&str, &str)] = &[("field", "edit"), ("item", "listitem"), ("link", "hyperlink"), ("tab", "tabitem")];

fn role_ok(want: &str, have: &str) -> bool {
    let want = ROLE_ALIASES.iter().find(|(a, _)| *a == want).map(|(_, b)| *b).unwrap_or(want);
    have.eq_ignore_ascii_case(want) || (want == "edit" && have.eq_ignore_ascii_case("document"))
}

fn element_thing(e: &Element) -> Thing {
    Thing {
        rect: e.rect,
        text: e.name.clone(),
        value: if e.password { None } else { e.value.clone() },
        vel: (0.0, 0.0),
        enabled: e.enabled,
        focused: e.focused,
        checked: e.checked,
        password: e.password,
        count: 1,
        r: Some(e.r),
    }
}

/// The colour of `blob(bg ...)`: whatever differs from the region's own background.
pub const BG: u32 = 0x0100_0000;

/// The most common colour among `px` (sampled), as 0xRRGGBB.
pub fn dominant(px: impl Iterator<Item = u32>) -> u32 {
    let mut counts: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    for p in px.step_by(3) {
        *counts.entry(p & 0x00ff_ffff).or_insert(0) += 1;
    }
    counts.into_iter().max_by_key(|&(c, n)| (n, c)).map(|(c, _)| c).unwrap_or(0)
}

/// Channel distance within `tol`.
pub fn color_near(p: u32, c: u32, tol: u32) -> bool {
    let d = |s: u32| (((p >> s) & 0xFF) as i32 - ((c >> s) & 0xFF) as i32).unsigned_abs();
    d(16) <= tol && d(8) <= tol && d(0) <= tol
}

/// Connected components (4-neighbour) of pixels near `color` inside `r`.
pub fn pixel_blobs(px: &Pixels, color: u32, tol: u32, r: Rect, min: u32, mark: &mut Vec<u32>) -> Vec<Thing> {
    let Some(r) = r.intersect(&px.bounds()) else {
        return Vec::new();
    };
    let n = (r.w * r.h) as usize;
    mark.clear();
    mark.resize(n, 0);
    let bg = (color & BG != 0).then(|| {
        dominant(
            (0..r.h)
                .flat_map(|y| (0..r.w).map(move |x| (x, y)))
                .map(|(x, y)| px.at(r.x + x, r.y + y)),
        )
    });
    // 0: not the colour, 1: the colour and not visited, 2: visited.
    for y in 0..r.h {
        for x in 0..r.w {
            let p = px.at(r.x + x, r.y + y);
            let hit = match bg {
                Some(b) => !color_near(p, b, tol),
                None => color_near(p, color, tol),
            };
            if hit {
                mark[(y * r.w + x) as usize] = 1;
            }
        }
    }
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for start in 0..n {
        if mark[start] != 1 {
            continue;
        }
        mark[start] = 2;
        stack.push(start);
        let (mut l, mut t, mut rr, mut b, mut count) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN, 0u32);
        while let Some(k) = stack.pop() {
            let (x, y) = ((k as i32) % r.w, (k as i32) / r.w);
            l = l.min(x);
            t = t.min(y);
            rr = rr.max(x);
            b = b.max(y);
            count += 1;
            let mut visit = |nx: i32, ny: i32| {
                if nx >= 0 && ny >= 0 && nx < r.w && ny < r.h {
                    let j = (ny * r.w + nx) as usize;
                    if mark[j] == 1 {
                        mark[j] = 2;
                        stack.push(j);
                    }
                }
            };
            visit(x - 1, y);
            visit(x + 1, y);
            visit(x, y - 1);
            visit(x, y + 1);
        }
        if count >= min {
            let mut th = Thing::at(Rect::new(r.x + l, r.y + t, rr - l + 1, b - t + 1));
            th.count = count;
            out.push(th);
        }
    }
    out
}

/// Blobs from sprite boxes: boxes of the colour, clipped to `r`, joined where they touch.
pub fn sprite_blobs(sprites: &[Sprite], color: u32, tol: u32, r: Rect, min: u32) -> Vec<Thing> {
    let mut parts: Vec<(Rect, (f64, f64))> = sprites
        .iter()
        // Sprites are what stands out from the background, whatever their colour.
        .filter(|s| color & BG != 0 || color_near(s.color, color, tol))
        .filter_map(|s| s.rect.intersect(&r).map(|c| (c, s.vel)))
        .collect();
    // Join touching boxes until nothing changes (a handful of boxes: quadratic is fine).
    let mut joined = true;
    while joined {
        joined = false;
        'outer: for i in 0..parts.len() {
            for j in i + 1..parts.len() {
                if parts[i].0.touches(&parts[j].0) {
                    let u = parts[i].0.union(&parts[j].0);
                    let v = parts[i].1;
                    parts[i] = (u, v);
                    parts.remove(j);
                    joined = true;
                    break 'outer;
                }
            }
        }
    }
    parts
        .into_iter()
        .filter_map(|(rect, vel)| {
            let area = (rect.w * rect.h) as u32;
            (area >= min).then(|| {
                let mut t = Thing::at(rect);
                t.count = area;
                t.vel = vel;
                t
            })
        })
        .collect()
}

/// Reads a [`Scene`]. `set` swaps in a newer one.
pub struct SceneSensors {
    pub scene: Arc<Scene>,
    mark: Vec<u32>,
}

impl SceneSensors {
    pub fn new(scene: Arc<Scene>) -> SceneSensors {
        SceneSensors { scene, mark: Vec::new() }
    }

    pub fn set(&mut self, scene: Arc<Scene>) {
        self.scene = scene;
    }

    fn scope_win(&self, s: &Scope) -> Option<&Window> {
        let k = s.window?;
        self.scene.windows.iter().find(|w| w.key == k)
    }

    /// Windows that belong to the scope: the window and others of its process (dialogs).
    fn in_scope(&self, s: &Scope, win: WinKey) -> bool {
        match self.scope_win(s) {
            None => s.window.is_none(),
            Some(w) => {
                win == w.key
                    || self
                        .scene
                        .windows
                        .iter()
                        .any(|o| o.key == win && o.pid == w.pid && w.pid != 0 && !o.own)
            }
        }
    }
}

impl Sensors for SceneSensors {
    fn caps(&self) -> Caps {
        self.scene.caps
    }

    fn frame_us(&self) -> u64 {
        self.scene.frame_us
    }

    fn scope(&mut self, s: &Scope) -> ScopeState {
        match s.window {
            None => ScopeState {
                alive: true,
                front: true,
                own: false,
                rect: Rect::new(-100_000, -100_000, 200_000, 200_000),
            },
            Some(_) => match self.scope_win(s) {
                None => ScopeState::default(),
                Some(w) => ScopeState {
                    alive: true,
                    // A dialog of the same app in front counts: input goes to the app.
                    front: w.front || self.scene.windows.iter().any(|o| o.front && o.pid == w.pid && w.pid != 0 && !o.own),
                    own: w.own,
                    rect: w.rect,
                },
            },
        }
    }

    fn element(&mut self, s: &Scope, q: &ElemRef) -> Option<Thing> {
        let els = &self.scene.elements;
        let found = match q {
            ElemRef::Ref(r) => els.iter().find(|e| e.r == *r && Some(e.win) == s.window.or(Some(e.win))),
            ElemRef::Focused => els.iter().find(|e| e.focused && self.in_scope(s, e.win)),
            ElemRef::Named { role, name } => {
                let want = name.to_lowercase();
                let ok = |e: &&Element| {
                    self.in_scope(s, e.win) && role.as_deref().is_none_or(|r| role_ok(r, &e.role)) && e.name.to_lowercase().contains(&want)
                };
                els.iter()
                    .filter(ok)
                    .min_by_key(|e| (e.name.to_lowercase() != want, e.rect.is_empty()))
            }
        };
        found.map(element_thing)
    }

    fn dialog(&mut self, s: &Scope, title: &str) -> Option<Thing> {
        let want = title.to_lowercase();
        self.scene
            .windows
            .iter()
            .filter(|w| !w.own && self.in_scope(s, w.key))
            .find(|w| w.title.to_lowercase().contains(&want))
            .map(|w| {
                let mut t = Thing::at(w.rect);
                t.text = w.title.clone();
                t.focused = w.front;
                t
            })
    }

    fn text_in(&mut self, _s: &Scope, r: Rect) -> Option<String> {
        let mut v: Vec<&(Rect, String)> = self
            .scene
            .texts
            .iter()
            .filter(|(b, _)| {
                let (cx, cy) = b.center();
                r.contains(cx, cy)
            })
            .collect();
        if v.is_empty() {
            return if self.scene.caps.ocr { Some(String::new()) } else { None };
        }
        v.sort_by_key(|(b, _)| (b.y / 8, b.x));
        Some(v.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" "))
    }

    fn blobs(&mut self, _s: &Scope, color: u32, tol: u32, r: Rect, min: u32) -> Vec<Thing> {
        let scene = self.scene.clone();
        match &scene.pixels {
            Some(px) => pixel_blobs(px, color, tol, r, min, &mut self.mark),
            None => sprite_blobs(&scene.sprites, color, tol, r, min),
        }
    }

    fn things_in(&mut self, s: &Scope, r: Rect) -> Vec<Thing> {
        let mut out: Vec<Thing> = self
            .scene
            .elements
            .iter()
            .filter(|e| self.in_scope(s, e.win) && !e.rect.is_empty())
            .filter(|e| {
                let (cx, cy) = e.rect.center();
                r.contains(cx, cy)
            })
            .map(element_thing)
            .collect();
        for sp in &self.scene.sprites {
            let (cx, cy) = sp.rect.center();
            if r.contains(cx, cy) {
                let mut t = Thing::at(sp.rect);
                t.vel = sp.vel;
                t.count = (sp.rect.w * sp.rect.h) as u32;
                out.push(t);
            }
        }
        for (b, text) in &self.scene.texts {
            let (cx, cy) = b.center();
            if r.contains(cx, cy) {
                let mut t = Thing::at(*b);
                t.text = text.clone();
                out.push(t);
            }
        }
        out
    }

    fn pixels(&mut self, _s: &Scope, r: Rect) -> Option<Vec<u32>> {
        if let Some(px) = &self.scene.pixels {
            let c = r.intersect(&px.bounds())?;
            let mut v = Vec::with_capacity((c.w * c.h) as usize);
            for y in c.y..c.bottom() {
                for x in c.x..c.right() {
                    v.push(px.at(x, y));
                }
            }
            return Some(v);
        }
        if !self.scene.caps.pixels {
            return None;
        }
        // Sprites only: paint them into a small mask, one value per sprite colour.
        let mut v = vec![0u32; (r.w.max(0) * r.h.max(0)) as usize];
        for sp in &self.scene.sprites {
            if let Some(c) = sp.rect.intersect(&r) {
                for y in c.y..c.bottom() {
                    for x in c.x..c.right() {
                        v[((y - r.y) * r.w + (x - r.x)) as usize] = sp.color | 0xFF00_0000;
                    }
                }
            }
        }
        Some(v)
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.scene.pointer
    }

    fn key_down(&mut self, key: &str) -> Option<bool> {
        self.scene
            .caps
            .keys
            .then(|| self.scene.keys_down.iter().any(|k| k.eq_ignore_ascii_case(key)))
    }

    fn user_input_ago_ms(&mut self) -> Option<u64> {
        let at = self.scene.user_input_us?;
        Some(self.scene.frame_us.saturating_sub(at) / 1000)
    }

    fn clock(&mut self) -> (u32, u32, u32) {
        self.scene.clock
    }
}

/// A scene that another thread updates: the engine's screen-store thread calls `publish` on every
/// change (then pokes the runtime); the runtime reads the newest at each tick.
#[derive(Clone, Default)]
pub struct SceneFeed(Arc<Mutex<Arc<Scene>>>);

impl SceneFeed {
    pub fn new(scene: Scene) -> SceneFeed {
        SceneFeed(Arc::new(Mutex::new(Arc::new(scene))))
    }

    pub fn publish(&self, scene: Scene) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Arc::new(scene);
    }

    /// Change the current scene in place (clones it once).
    pub fn update(&self, f: impl FnOnce(&mut Scene)) {
        let mut g = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let mut s = (**g).clone();
        f(&mut s);
        *g = Arc::new(s);
    }

    pub fn latest(&self) -> Arc<Scene> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn sensors(&self) -> FeedSensors {
        FeedSensors {
            feed: self.clone(),
            inner: SceneSensors::new(self.latest()),
        }
    }
}

/// [`SceneSensors`] over a [`SceneFeed`]: takes the newest scene at the start of each tick.
pub struct FeedSensors {
    feed: SceneFeed,
    inner: SceneSensors,
}

impl Sensors for FeedSensors {
    fn caps(&self) -> Caps {
        self.inner.caps()
    }
    fn begin(&mut self, now_us: u64) {
        self.inner.set(self.feed.latest());
        self.inner.begin(now_us);
    }
    fn frame_us(&self) -> u64 {
        self.inner.frame_us()
    }
    fn scope(&mut self, s: &Scope) -> ScopeState {
        self.inner.scope(s)
    }
    fn element(&mut self, s: &Scope, q: &ElemRef) -> Option<Thing> {
        self.inner.element(s, q)
    }
    fn dialog(&mut self, s: &Scope, title: &str) -> Option<Thing> {
        self.inner.dialog(s, title)
    }
    fn text_in(&mut self, s: &Scope, r: Rect) -> Option<String> {
        self.inner.text_in(s, r)
    }
    fn blobs(&mut self, s: &Scope, color: u32, tol: u32, r: Rect, min: u32) -> Vec<Thing> {
        self.inner.blobs(s, color, tol, r, min)
    }
    fn things_in(&mut self, s: &Scope, r: Rect) -> Vec<Thing> {
        self.inner.things_in(s, r)
    }
    fn pixels(&mut self, s: &Scope, r: Rect) -> Option<Vec<u32>> {
        self.inner.pixels(s, r)
    }
    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.inner.pointer()
    }
    fn key_down(&mut self, key: &str) -> Option<bool> {
        self.inner.key_down(key)
    }
    fn user_input_ago_ms(&mut self) -> Option<u64> {
        self.inner.user_input_ago_ms()
    }
    fn clock(&mut self) -> (u32, u32, u32) {
        self.inner.clock()
    }
    fn frame(&mut self, s: &Scope, r: Rect) -> Option<RegionFrame> {
        self.inner.frame(s, r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: i32, h: i32) -> Pixels {
        Pixels {
            origin: (100, 50),
            w,
            h,
            px: Arc::new(vec![0xFFFF_FFFF; (w * h) as usize]),
        }
    }

    #[test]
    fn pixel_blobs_find_two_boxes() {
        let mut f = frame(40, 20);
        let px = Arc::make_mut(&mut f.px);
        for y in 5..10 {
            for x in 2..6 {
                px[(y * 40 + x) as usize] = 0xFF53_5353;
            }
            for x in 20..30 {
                px[(y * 40 + x) as usize] = 0xFF55_5555;
            }
        }
        let mut mark = Vec::new();
        let v = pixel_blobs(&f, 0x535353, 10, Rect::new(100, 50, 40, 20), 4, &mut mark);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].rect, Rect::new(102, 55, 4, 5));
        assert_eq!(v[1].rect, Rect::new(120, 55, 10, 5));
        assert_eq!(v[1].count, 50);
        // Clipped to a region, and the minimum size drops the small one.
        let v = pixel_blobs(&f, 0x535353, 10, Rect::new(100, 50, 40, 20), 30, &mut mark);
        assert_eq!(v.len(), 1);
        let v = pixel_blobs(&f, 0x535353, 10, Rect::new(125, 50, 40, 20), 4, &mut mark);
        assert_eq!(v[0].rect, Rect::new(125, 55, 5, 5));
    }

    #[test]
    fn sprite_blobs_join_touching() {
        let s = [
            Sprite {
                color: 0xFF0000,
                rect: Rect::new(0, 0, 10, 10),
                vel: (0.0, 0.0),
            },
            Sprite {
                color: 0xFE0101,
                rect: Rect::new(10, 0, 10, 10),
                vel: (0.0, 0.0),
            },
            Sprite {
                color: 0x00FF00,
                rect: Rect::new(30, 0, 10, 10),
                vel: (0.0, 0.0),
            },
        ];
        let v = sprite_blobs(&s, 0xFF0000, 5, Rect::new(0, 0, 100, 100), 1);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].rect, Rect::new(0, 0, 20, 10));
    }

    #[test]
    fn elements_by_name_role_and_scope() {
        let scene = Scene {
            caps: Caps::ALL,
            windows: vec![
                Window {
                    key: 1,
                    pid: 7,
                    title: "Game".into(),
                    rect: Rect::new(0, 0, 800, 600),
                    own: false,
                    front: true,
                },
                Window {
                    key: 2,
                    pid: 7,
                    title: "Session expiring".into(),
                    rect: Rect::new(100, 100, 300, 200),
                    own: false,
                    front: false,
                },
                Window {
                    key: 3,
                    pid: 9,
                    title: "Other app".into(),
                    ..Window::default()
                },
            ],
            elements: vec![
                Element {
                    win: 1,
                    r: 4,
                    role: "button".into(),
                    name: "Continue later".into(),
                    enabled: true,
                    rect: Rect::new(10, 10, 50, 20),
                    ..Element::default()
                },
                Element {
                    win: 1,
                    r: 5,
                    role: "button".into(),
                    name: "Continue".into(),
                    enabled: false,
                    rect: Rect::new(10, 40, 50, 20),
                    ..Element::default()
                },
                Element {
                    win: 1,
                    r: 6,
                    role: "edit".into(),
                    name: "Password".into(),
                    value: Some("hunter2".into()),
                    password: true,
                    ..Element::default()
                },
                Element {
                    win: 3,
                    r: 5,
                    role: "button".into(),
                    name: "Continue".into(),
                    ..Element::default()
                },
            ],
            ..Scene::default()
        };
        let mut s = SceneSensors::new(Arc::new(scene));
        let sc = Scope::window(1, "w1", Frame::default());
        let q = ElemRef::Named {
            role: Some("button".into()),
            name: "continue".into(),
        };
        // The exact name wins over a longer one that contains it.
        let t = s.element(&sc, &q).unwrap();
        assert_eq!(t.r, Some(5));
        assert!(!t.enabled);
        // A password field never gives its value.
        let p = s.element(&sc, &ElemRef::Ref(6)).unwrap();
        assert!(p.password && p.value.is_none());
        // Dialogs of the same app are in scope, other apps are not.
        assert!(s.dialog(&sc, "expiring").is_some());
        assert!(s.dialog(&sc, "other app").is_none());
        assert!(s.scope(&sc).front);
        assert!(!s.scope(&Scope::window(9, "w9", Frame::default())).alive);
    }
}
