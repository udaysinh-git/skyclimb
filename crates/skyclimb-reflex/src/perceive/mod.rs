//! Sensors over the live screen store (`skyclimb-perceive`).
//!
//! [`StoreSensors`] implements [`Sensors`] by reading the store's live layer, never its lock:
//!
//! - `blob(...)`, `diff(...)`: a watched region per rect the program reads, registered on first
//!   use. The capture thread computes its colour blobs (exact colour and tolerance, box,
//!   centroid, mean colour, velocity in pixels per second) on every frame that touches it,
//!   before any OCR. Until the first evaluation, sprites with a mean colour within the tolerance
//!   stand in.
//! - `text(x,y,w,h)`: a text region, read by OCR off the capture thread when its pixels change
//!   (rate limited); until the first read, the scene pass's OCR text in the rect stands in.
//! - Elements: the UIA snapshot with the focus bit; values come from the engine's value events,
//!   and an element whose value is older than `value_max_age_ms` is read again on demand through
//!   the engine's callback.
//! - `frame_us`: the capture time of the newest change, on the runtime's clock.
//!
//! [`connect`] makes every store wake-up poke the runtime, so programs evaluate on each new frame
//! or UIA change instead of waiting for the next tick.

pub mod sim;

use crate::lang::ElemRef;
use crate::runtime::Poke;
use crate::sense::{Caps, Scope, ScopeState, Sensors, Sprite, sprite_blobs};
use crate::value::{Rect, Thing};
use skyclimb_perceive::live::{LiveElement, LiveWindow, SpriteSnap, UiaSnap};
use skyclimb_perceive::{ColourQuery, Live, Place, RegionSpec, RegionWatch, TextOpts};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

fn pr(r: &skyclimb_perceive::Rect) -> Rect {
    Rect::new(r.x, r.y, r.w, r.h)
}

fn sr(r: &Rect) -> skyclimb_perceive::Rect {
    skyclimb_perceive::Rect::new(r.x, r.y, r.w, r.h)
}

/// Maps store times to runtime times: `runtime_us = store_us + offset`.
#[derive(Clone)]
pub struct ClockLink {
    live: Arc<Live>,
    offset: Arc<AtomicI64>,
}

impl ClockLink {
    /// Call once with `runtime.clock_us()` right after the runtime starts.
    pub fn sync(&self, runtime_now_us: u64) {
        self.offset
            .store(runtime_now_us as i64 - self.live.now_us() as i64, Ordering::Release);
    }

    pub fn to_runtime(&self, store_us: u64) -> u64 {
        (store_us as i64 + self.offset.load(Ordering::Acquire)).max(0) as u64
    }

    pub fn to_store(&self, runtime_us: u64) -> u64 {
        (runtime_us as i64 - self.offset.load(Ordering::Acquire)).max(0) as u64
    }
}

type PointerHook = Box<dyn FnMut() -> Option<(i32, i32)> + Send>;
type KeyHook = Box<dyn FnMut(&str) -> Option<bool> + Send>;
type UserHook = Box<dyn FnMut() -> Option<u64> + Send>;
type ClockHook = Box<dyn FnMut() -> (u32, u32, u32) + Send>;

/// What the store does not know, from the engine.
#[derive(Default)]
pub struct EngineSense {
    /// The pointer in screen pixels (`GetCursorPos`).
    pub pointer: Option<PointerHook>,
    /// A key held by the user (`GetAsyncKeyState`), lower case names.
    pub key: Option<KeyHook>,
    /// Milliseconds since the user's last real input (the takeover monitor).
    pub user_input_ago_ms: Option<UserHook>,
    /// Local wall clock (hour, minute, second).
    pub clock: Option<ClockHook>,
}

struct Watched {
    w: RegionWatch,
    used_us: u64,
}

/// [`Sensors`] over the store's live layer. Build it, hand it to `Runtime::start`, then call
/// `clock.sync(rt.clock_us())` and [`connect`].
pub struct StoreSensors {
    live: Arc<Live>,
    clock: ClockLink,
    engine: EngineSense,
    uia: Arc<UiaSnap>,
    sprites: Arc<SpriteSnap>,
    texts: Arc<Vec<(skyclimb_perceive::Rect, String)>>,
    regions: HashMap<Rect, Watched>,
    now_us: u64,
    frame_us: u64,
    last_reads: HashMap<(u32, u64), u64>,
    /// Re-read an element's value through the engine when the newest is older than this.
    /// None: only events and reads update values.
    pub value_max_age_ms: Option<u64>,
    /// A region nobody read for this long is disarmed.
    pub region_idle_ms: u64,
    /// OCR rate limit for text regions.
    pub text_interval_ms: u32,
}

impl StoreSensors {
    pub fn new(live: Arc<Live>, engine: EngineSense) -> StoreSensors {
        let clock = ClockLink {
            offset: Arc::new(AtomicI64::new(-(live.now_us() as i64))),
            live: live.clone(),
        };
        StoreSensors {
            uia: live.uia(),
            sprites: live.sprites(),
            texts: live.texts(),
            live,
            clock,
            engine,
            regions: HashMap::new(),
            now_us: 0,
            frame_us: 0,
            last_reads: HashMap::new(),
            value_max_age_ms: Some(1000),
            region_idle_ms: 3000,
            text_interval_ms: 250,
        }
    }

    /// The clock link (keep a clone to sync it once the runtime runs).
    pub fn clock(&self) -> ClockLink {
        self.clock.clone()
    }

    /// Regions armed in the store for the programs right now.
    pub fn regions(&self) -> usize {
        self.regions.len()
    }

    fn region(&mut self, r: Rect) -> &RegionWatch {
        let now = self.now_us;
        let live = &self.live;
        let e = self.regions.entry(r).or_insert_with(|| Watched {
            w: live.watch_region(RegionSpec::screen(sr(&r))),
            used_us: now,
        });
        e.used_us = now;
        &e.w
    }

    fn window(&self, s: &Scope) -> Option<&LiveWindow> {
        let k = s.window?;
        self.uia.window_by_hwnd(k as isize)
    }

    /// Windows that count as the scope: the window and others of its process (dialogs).
    fn in_scope(&self, s: &Scope, win: u32) -> bool {
        match self.window(s) {
            None => s.window.is_none(),
            Some(w) => {
                win == w.info.n
                    || self
                        .uia
                        .window(win)
                        .is_some_and(|o| o.info.pid == w.info.pid && w.info.pid != 0 && !o.info.own)
            }
        }
    }

    fn thing(&mut self, e: &LiveElement) -> Thing {
        let mut value = if e.password { None } else { e.value.clone() };
        // A stale value is read again through the engine, at most every 100 ms per element.
        if let Some(max) = self.value_max_age_ms
            && !e.password
            && self.live.has_value_reader()
        {
            let now = self.clock.to_store(self.now_us);
            let last = self.last_reads.get(&(e.win, e.r)).copied().unwrap_or(0);
            if now.saturating_sub(e.value_us) > max * 1000 && now.saturating_sub(last) > 100_000 {
                self.last_reads.insert((e.win, e.r), now);
                value = self.live.read_value(e.win, e.r);
                self.uia = self.live.uia();
            }
        }
        Thing {
            rect: pr(&e.rect),
            text: e.name.clone(),
            value,
            vel: (0.0, 0.0),
            enabled: e.enabled,
            focused: e.focused,
            checked: e.checked,
            password: e.password,
            count: 1,
            r: Some(e.r),
        }
    }

    fn live_sprites(&self) -> Vec<Sprite> {
        self.sprites
            .sprites
            .iter()
            .map(|s| Sprite {
                color: s.rgb,
                rect: pr(&s.rect),
                vel: (s.vel.0 as f64, s.vel.1 as f64),
            })
            .collect()
    }
}

const ROLE_ALIASES: &[(&str, &str)] = &[("field", "edit"), ("item", "listitem"), ("link", "hyperlink"), ("tab", "tabitem")];

fn role_ok(want: &str, have: &str) -> bool {
    let want = ROLE_ALIASES.iter().find(|(a, _)| *a == want).map(|(_, b)| *b).unwrap_or(want);
    have.eq_ignore_ascii_case(want) || (want == "edit" && have.eq_ignore_ascii_case("document"))
}

impl Sensors for StoreSensors {
    fn caps(&self) -> Caps {
        Caps {
            uia: true,
            pixels: true,
            ocr: true,
            keys: self.engine.key.is_some(),
            user: self.engine.user_input_ago_ms.is_some(),
        }
    }

    fn begin(&mut self, now_us: u64) {
        self.now_us = now_us;
        self.uia = self.live.uia();
        self.sprites = self.live.sprites();
        self.texts = self.live.texts();
        let w = self.live.last_wake();
        self.frame_us = self.frame_us.max(self.clock.to_runtime(w.capture_us));
        let idle = self.region_idle_ms * 1000;
        self.regions.retain(|_, r| now_us.saturating_sub(r.used_us) <= idle);
        if self.last_reads.len() > 512 {
            self.last_reads.clear();
        }
    }

    fn frame_us(&self) -> u64 {
        self.frame_us
    }

    fn scope(&mut self, s: &Scope) -> ScopeState {
        match s.window {
            None => ScopeState {
                alive: true,
                front: true,
                own: false,
                rect: Rect::new(-100_000, -100_000, 200_000, 200_000),
            },
            Some(_) => match self.window(s) {
                None => ScopeState::default(),
                Some(w) => ScopeState {
                    alive: !w.info.minimized,
                    front: w.front
                        || self
                            .uia
                            .windows
                            .iter()
                            .any(|o| o.front && o.info.pid == w.info.pid && w.info.pid != 0 && !o.info.own),
                    own: w.info.own,
                    rect: pr(&w.info.rect),
                },
            },
        }
    }

    fn element(&mut self, s: &Scope, q: &ElemRef) -> Option<Thing> {
        let uia = self.uia.clone();
        let n = self.window(s).map(|w| w.info.n);
        let found = match q {
            ElemRef::Ref(r) => uia.elements.iter().find(|e| e.r == *r && n.is_none_or(|n| e.win == n)),
            ElemRef::Focused => uia.elements.iter().find(|e| e.focused && self.in_scope(s, e.win)),
            ElemRef::Named { role, name } => {
                let want = name.to_lowercase();
                uia.elements
                    .iter()
                    .filter(|e| {
                        self.in_scope(s, e.win)
                            && role.as_deref().is_none_or(|r| role_ok(r, &e.role))
                            && e.name.to_lowercase().contains(&want)
                    })
                    .min_by_key(|e| (e.name.to_lowercase() != want, e.rect.is_empty()))
            }
        };
        found.map(|e| self.thing(e))
    }

    fn dialog(&mut self, s: &Scope, title: &str) -> Option<Thing> {
        let want = title.to_lowercase();
        self.uia
            .windows
            .iter()
            .filter(|w| !w.info.own && !w.excluded && !w.info.minimized && self.in_scope(s, w.info.n))
            .find(|w| w.info.title.to_lowercase().contains(&want))
            .map(|w| {
                let mut t = Thing::at(pr(&w.info.rect));
                t.text = w.info.title.clone();
                t.focused = w.front;
                t
            })
    }

    fn text_in(&mut self, _s: &Scope, r: Rect) -> Option<String> {
        let every = self.text_interval_ms;
        let w = self.region(r).clone();
        w.want(false, Some(TextOpts { min_interval_ms: every }));
        if let Some(t) = w.text() {
            return Some(t.text.clone());
        }
        // Until the first read: what the scene pass read there, and UIA text elements.
        let mut v: Vec<(Rect, String)> = self
            .texts
            .iter()
            .map(|(b, t)| (pr(b), t.clone()))
            .chain(
                self.uia
                    .elements
                    .iter()
                    .filter(|e| e.role == "text" && !e.name.is_empty())
                    .map(|e| (pr(&e.rect), e.name.clone())),
            )
            .filter(|(b, _)| {
                let (cx, cy) = b.center();
                r.contains(cx, cy)
            })
            .collect();
        v.sort_by_key(|(b, _)| (b.y / 8, b.x));
        Some(v.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" "))
    }

    fn blobs(&mut self, _s: &Scope, color: u32, tol: u32, r: Rect, min: u32) -> Vec<Thing> {
        let q = if color & crate::sense::BG != 0 {
            ColourQuery::background(tol.min(255) as u8).min(min.max(1))
        } else {
            ColourQuery::new(color, tol.min(255) as u8).min(min.max(1))
        };
        let w = self.region(r).clone();
        w.add_colour(q);
        if let Some(fe) = w.features()
            && let Some(h) = fe.colour(&q)
        {
            self.frame_us = self.frame_us.max(self.clock.to_runtime(fe.capture_us));
            return h
                .blobs
                .iter()
                .map(|b| {
                    let mut t = Thing::at(pr(&b.rect));
                    t.count = b.count;
                    t.vel = (b.vel.0 as f64, b.vel.1 as f64);
                    t
                })
                .collect();
        }
        // Not evaluated yet: sprites of that colour.
        sprite_blobs(&self.live_sprites(), color, tol, r, min)
    }

    fn things_in(&mut self, s: &Scope, r: Rect) -> Vec<Thing> {
        let uia = self.uia.clone();
        let mut out: Vec<Thing> = Vec::new();
        let inside: Vec<&LiveElement> = uia
            .elements
            .iter()
            .filter(|e| self.in_scope(s, e.win) && !e.rect.is_empty())
            .filter(|e| {
                let (cx, cy) = pr(&e.rect).center();
                r.contains(cx, cy)
            })
            .collect();
        for e in inside {
            out.push(self.thing(e));
        }
        for sp in self.live_sprites() {
            let (cx, cy) = sp.rect.center();
            if r.contains(cx, cy) {
                let mut t = Thing::at(sp.rect);
                t.vel = sp.vel;
                t.count = (sp.rect.w * sp.rect.h) as u32;
                out.push(t);
            }
        }
        for (b, text) in self.texts.iter() {
            let b = pr(b);
            let (cx, cy) = b.center();
            if r.contains(cx, cy) {
                let mut t = Thing::at(b);
                t.text = text.clone();
                out.push(t);
            }
        }
        out
    }

    fn pixels(&mut self, _s: &Scope, r: Rect) -> Option<Vec<u32>> {
        let w = self.region(r).clone();
        w.want(true, None);
        let fe = w.features()?;
        let px = fe.pixels.as_ref()?;
        self.frame_us = self.frame_us.max(self.clock.to_runtime(fe.capture_us));
        Some(px.as_ref().clone())
    }

    fn frame(&mut self, _s: &Scope, r: Rect) -> Option<crate::sense::RegionFrame> {
        let w = self.region(r).clone();
        w.want(true, None);
        let fe = w.features()?;
        let px = fe.pixels.clone()?;
        if px.len() != (fe.rect.w * fe.rect.h) as usize {
            return None;
        }
        self.frame_us = self.frame_us.max(self.clock.to_runtime(fe.capture_us));
        Some(crate::sense::RegionFrame {
            px,
            w: fe.rect.w,
            h: fe.rect.h,
            capture_us: fe.capture_us,
            changes: fe.changes,
        })
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.engine.pointer.as_mut().and_then(|f| f())
    }

    fn key_down(&mut self, key: &str) -> Option<bool> {
        self.engine.key.as_mut().and_then(|f| f(key))
    }

    fn user_input_ago_ms(&mut self) -> Option<u64> {
        self.engine.user_input_ago_ms.as_mut().and_then(|f| f())
    }

    fn clock(&mut self) -> (u32, u32, u32) {
        match self.engine.clock.as_mut() {
            Some(f) => f(),
            None => {
                // UTC when the engine gives no local clock.
                let s = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                ((s / 3600 % 24) as u32, (s / 60 % 60) as u32, (s % 60) as u32)
            }
        }
    }
}

/// Pokes the runtime on every store wake-up (a new frame for a watched region, sprites, a UIA
/// change, a text read). Returns the subscription id: pass it to `live.unsubscribe` before the
/// runtime goes, or the store keeps the runtime alive.
pub fn connect(live: &Live, poke: Poke) -> u64 {
    live.subscribe(move |_| poke.poke())
}

/// A text region read once on demand (for a caller outside a program).
pub fn read_text_now(live: &Live, r: Rect, timeout: std::time::Duration) -> Option<String> {
    let w = live.read_text(Place::Screen(sr(&r)), TextOpts::default());
    let until = std::time::Instant::now() + timeout;
    loop {
        if let Some(t) = w.text() {
            return Some(t.text.clone());
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        live.wait(live.last_wake().seq, left.min(std::time::Duration::from_millis(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use skyclimb_perceive::feed::{FeedEvent, UiaElement, UiaWindow};
    use skyclimb_perceive::frame::{Frame as PFrame, pack};
    use skyclimb_perceive::{Perceiver, Settings, Store};

    fn store() -> (Perceiver, Arc<Live>) {
        let mut p = Perceiver::new(Store::new(Settings {
            detector: false,
            ocr: false,
            ..Settings::default()
        }));
        p.feed(FeedEvent::Windows(vec![UiaWindow {
            n: 1,
            hwnd: 77,
            pid: 9,
            title: "Game".into(),
            app: "game.exe".into(),
            rect: skyclimb_perceive::Rect::new(0, 0, 800, 400),
            own: false,
            z: 0,
            minimized: false,
        }]));
        p.feed(FeedEvent::Foreground(1));
        let live = p.live();
        (p, live)
    }

    #[test]
    fn elements_focus_and_value_events() {
        let (mut p, live) = store();
        p.feed(FeedEvent::Elements {
            win: 1,
            elements: vec![UiaElement {
                r: 5,
                role: "edit".into(),
                name: "Answer".into(),
                value: Some("a".into()),
                rect: skyclimb_perceive::Rect::new(10, 10, 100, 20),
                enabled: true,
                focused: true,
                ..UiaElement::default()
            }],
            complete: true,
        });
        let mut s = StoreSensors::new(live.clone(), EngineSense::default());
        s.value_max_age_ms = None;
        let sc = Scope::window(77, "w1", crate::value::Frame::default());
        s.begin(1);
        let t = s.element(&sc, &ElemRef::Ref(5)).unwrap();
        assert!(t.focused);
        assert_eq!(t.value.as_deref(), Some("a"));
        assert!(s.scope(&sc).front);
        p.value_changed(1, 5, Some("a🔥".into()), live.now_us());
        s.begin(2);
        assert_eq!(s.element(&sc, &ElemRef::Focused).unwrap().value.as_deref(), Some("a🔥"));
        // An on-demand read through the engine when the value is old.
        live.set_value_reader(Some(Arc::new(|_, _| {
            Some(skyclimb_perceive::live::ValueRead {
                value: Some("fresh".into()),
                ..Default::default()
            })
        })));
        s.value_max_age_ms = Some(0);
        std::thread::sleep(std::time::Duration::from_millis(2));
        s.begin(live.now_us() + 1_000_000);
        assert_eq!(s.element(&sc, &ElemRef::Ref(5)).unwrap().value.as_deref(), Some("fresh"));
    }

    #[test]
    fn blobs_come_from_a_watched_region_with_velocity() {
        let (mut p, live) = store();
        let mut s = StoreSensors::new(live.clone(), EngineSense::default());
        let sc = Scope::window(77, "w1", crate::value::Frame::default());
        let region = Rect::new(100, 200, 500, 60);
        s.begin(0);
        // First call arms the region; nothing evaluated yet.
        assert!(s.blobs(&sc, 0x535353, 30, region, 20).is_empty());
        assert_eq!(s.regions(), 1);
        let mut x = 560;
        for i in 0..10u64 {
            let mut f = PFrame::new(800, 400, pack(247, 247, 247));
            f.fill(skyclimb_perceive::Rect::new(x, 220, 20, 40), pack(0x53, 0x53, 0x53));
            let u = skyclimb_perceive::Update {
                moves: vec![],
                dirty: vec![f.bounds()],
            };
            if i == 0 {
                p.look_at(0, (0, 0), &f, 0);
            } else {
                p.update_at(0, (0, 0), &f, &u, i * 16_667);
            }
            x -= 8;
        }
        s.begin(1);
        let v = s.blobs(&sc, 0x535353, 30, region, 20);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].rect.x, 488);
        assert!((v[0].vel.0 + 480.0).abs() < 20.0, "{:?}", v[0].vel);
        assert!(s.frame_us() > 0);
        // Pixels of a region for diff().
        let px = s.pixels(&sc, Rect::new(100, 200, 10, 10));
        assert!(px.is_none(), "not evaluated before a frame");
    }
}
