//! Glue between the engine and `skyclimb-reflex` (see crates/skyclimb-reflex/INTEGRATION.md).
//! One runtime per engine, kept in `REFLEX` beside the engine so tool calls, the control pipe and
//! the stop reach it without the engine lock.
//!
//! What it does:
//! - `Reflex::start` builds the runtime with its own injector (same stop signal, policy, takeover
//!   monitor as `keys::Keys`), sensors fed from the screen store, and hooks that drive the status
//!   caption. End reports reach the model through `rt.take_reports()` in `serve::notes`.
//! - `scene_from_store` turns the perceive store (UIA elements, windows, OCR text, sprites) plus
//!   the latest frame crop into the reflex `Scene` the runtime reads each tick.
//! - `EngineHooks` focuses fields, refuses password fields and re-reads values through UIA, and
//!   checks that no point lands on one of skyclimb's own windows.

use crate::sys::win32::{self, Hwnd};
use skyclimb_reflex::act::{FieldHooks, FieldTarget, Focus, InjectorActuator};
use skyclimb_reflex::program::Limits;
use skyclimb_reflex::runtime::{Hooks, Runtime};
use skyclimb_reflex::sense::{Caps, Element, Pixels, Scene, SceneFeed, Scope, Sprite, Window};
use skyclimb_reflex::value::{Frame, Rect};
use std::sync::Arc;
use std::time::Instant;

/// The engine's reflex runtime and the scene feed it reads.
pub struct Reflex {
    pub rt: Runtime,
    pub feed: SceneFeed,
    /// The sensors read the store's live layer (no scene feed needed).
    store: bool,
    epoch: Instant,
}

impl Reflex {
    /// `inj` is a fresh injector built the way `keys::Keys::new` builds the engine's (set_stop,
    /// policy, attach(monitor)); the actuator turns pointer restore off and pins no generation.
    /// `caption` shows status lines (see INTEGRATION.md, status line).
    /// Starts the runtime. `inj` is a fresh injector built the way `keys::Keys::new` builds the
    /// engine's; `caption` shows status lines. The sensors read the store's live layer when `live`
    /// is given (pixels at frame rate, OCR on
    /// demand, UIA values and focus without the store lock); else the scene feed.
    pub fn start_with(
        limits: Limits,
        inj: skyclimb_input::Injector,
        stop: skyclimb_input::StopSignal,
        hooks: EngineHooks,
        caption: impl Fn(&str) + Send + Sync + 'static,
        live: Option<(Arc<skyclimb_perceive::Live>, skyclimb_reflex::perceive::EngineSense)>,
    ) -> Reflex {
        // What this engine can sense, from the first scene on (a program is checked against it when
        // armed, before the runtime has read a newer scene). Pixels come with the store's region feed.
        let feed = SceneFeed::new(Scene {
            caps: Caps {
                uia: true,
                pixels: false,
                ocr: true,
                keys: true,
                user: true,
            },
            ..Scene::default()
        });
        let act = Timed(InjectorActuator::new(inj, hooks));
        let caption = Arc::new(caption);
        let c2 = caption.clone();
        let hooks = Hooks {
            on_end: Some(Box::new(move |s| {
                // The report itself reaches the model through take_reports in serve::notes; the
                // caption tells the user.
                c2(&format!("watch ended: {}", s.line()));
            })),
            on_status: Some(Box::new(move |lines| {
                match lines.first() {
                    Some(first) => {
                        let more = if lines.len() > 1 {
                            format!(" (+{} more)", lines.len() - 1)
                        } else {
                            String::new()
                        };
                        caption(&format!("watching: {first}{more}"));
                    }
                    // The last program ended: the status line goes.
                    None => caption(""),
                }
            })),
        };
        let (rt, store) = match live {
            Some((live, sense)) => {
                let s = skyclimb_reflex::perceive::StoreSensors::new(live.clone(), sense);
                let clock = s.clock();
                let s = Stamped(s);
                let rt = Runtime::start(limits, Box::new(s), Box::new(act), Some(stop), hooks);
                clock.sync(rt.clock_us());
                // Every store wake-up (a frame touching a watched region, a UIA change) pokes the
                // runtime, so programs evaluate on the new frame.
                skyclimb_reflex::perceive::connect(&live, rt.poke_handle());
                (rt, true)
            }
            None => (
                Runtime::start(limits, Box::new(Stamped(feed.sensors())), Box::new(act), Some(stop), hooks),
                false,
            ),
        };
        Reflex {
            rt,
            feed,
            store,
            epoch: Instant::now(),
        }
    }

    /// Publishes a new scene and wakes the runtime. Call from the perceive service after each
    /// `look` or `update` that touched a window with an armed program (or simply every frame:
    /// building the scene is cheap next to the capture).
    pub fn publish(&self, mut scene: Scene) {
        scene.frame_us = self.epoch.elapsed().as_micros() as u64;
        self.feed.publish(scene);
        self.rt.poke_handle().poke();
    }

    /// Time since the runtime's epoch, for `user_input_us` and similar.
    pub fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }
}

/// The scope of a program armed on `wN` (or a picture `cN`, whose frame maps picture pixels).
pub fn scope_for(n: u32, hwnd: Hwnd, picture: Option<&crate::extras::vision::Capture>) -> Scope {
    let frame = match picture {
        Some(c) => Frame {
            origin: (c.src[0], c.src[1]),
            scale: (c.src[2] - c.src[0]) as f64 / c.w.max(1) as f64,
        },
        None => Frame::default(),
    };
    let label = match picture {
        Some(c) => format!("c{}", c.id),
        None => format!("w{n}"),
    };
    Scope::window(hwnd as i64, &label, frame)
}

fn rect(r: &skyclimb_perceive::Rect) -> Rect {
    Rect::new(r.x, r.y, r.w, r.h)
}

/// A reflex scene from the store, plus a crop of the latest frame over the armed regions.
/// `regions` are the screen rects programs watch (from `Runtime::list` scopes); pixels outside them
/// are not copied.
pub fn scene_from_store(
    store: &skyclimb_perceive::Store,
    windows: &[skyclimb_perceive::UiaWindow],
    frame: Option<(&skyclimb_perceive::Frame, (i32, i32))>,
    crop: Option<skyclimb_perceive::Rect>,
    user_input_us: Option<u64>,
    clock: (u32, u32, u32),
) -> Scene {
    use skyclimb_perceive::scene::st;
    use skyclimb_perceive::store::Src;
    let fg = store.foreground();
    let hw: std::collections::HashMap<u32, isize> = windows.iter().map(|w| (w.n, w.hwnd)).collect();
    let mut sc = Scene {
        caps: Caps {
            uia: true,
            pixels: frame.is_some(),
            ocr: true,
            keys: true,
            user: true,
        },
        ..Scene::default()
    };
    sc.windows = windows
        .iter()
        .filter(|w| !w.minimized)
        .map(|w| Window {
            key: w.hwnd as i64,
            pid: w.pid,
            title: w.title.clone(),
            rect: rect(&w.rect),
            own: w.own,
            front: Some(w.n) == fg,
        })
        .collect();
    for e in store.elements() {
        let win = hw.get(&e.win).copied().unwrap_or(0) as i64;
        match (e.src, e.id) {
            (Src::Uia, skyclimb_perceive::Id::E { r, .. }) => sc.elements.push(Element {
                win,
                r,
                role: e.role.clone(),
                name: e.text.clone(),
                value: if e.state & st::PASSWORD != 0 { None } else { e.value.clone() },
                rect: rect(&e.rect),
                enabled: e.state & st::DISABLED == 0,
                focused: false, // the store has no focus bit yet; see INTEGRATION.md
                checked: e.state & st::CHECKED != 0,
                password: e.state & st::PASSWORD != 0,
            }),
            (Src::Sprite, _) => sc.sprites.push(Sprite {
                color: 0, // the store keeps a colour name only; blobs read pixels when present
                rect: rect(&e.rect),
                vel: (e.vel.0 as f64 * 60.0, e.vel.1 as f64 * 60.0),
            }),
            _ if !e.text.is_empty() => sc.texts.push((rect(&e.rect), e.text.clone())),
            _ => {}
        }
    }
    if let (Some((f, o)), Some(c)) = (frame, crop) {
        // Copy only the watched region (a 500x60 strip is 120 KB; a full 1080p frame is 8 MB).
        let (x0, y0) = ((c.x - o.0).max(0), (c.y - o.1).max(0));
        let (x1, y1) = ((c.x + c.w - o.0).min(f.w), (c.y + c.h - o.1).min(f.h));
        if x1 > x0 && y1 > y0 {
            let mut px = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
            for y in y0..y1 {
                let row = (y * f.w) as usize;
                px.extend_from_slice(&f.px[row + x0 as usize..row + x1 as usize]);
            }
            sc.pixels = Some(Pixels {
                origin: (x0 + o.0, y0 + o.1),
                w: x1 - x0,
                h: y1 - y0,
                px: Arc::new(px),
            });
        }
    }
    sc.pointer = win32::cursor_pos();
    sc.user_input_us = user_input_us;
    sc.clock = clock;
    sc
}

/// What the hooks need to know about a field: read through the engine's UIA worker.
pub struct FieldNode {
    pub password: bool,
    pub focused: bool,
    pub value: Option<String>,
}

/// Field and point checks through the engine. The closures wrap the UIA worker, so this file does
/// not depend on its internals (see INTEGRATION.md, "Hooks", for their bodies):
/// - `node(hwnd, r)`: `worker.run(|u| u.resolve_live(hwnd, &key))` with the key from the window's
///   `RefTable`, mapped to `FieldNode` (password read fails closed);
/// - `set_focus(hwnd, r)`: the engine's focus op on that ref; true when it took;
/// - `top_at(x, y)`: the top-level window under a point (`uia::element_at` or WindowFromPoint and
///   `win32::root_of`).
pub struct EngineHooks {
    pub node: Box<dyn Fn(Hwnd, u64) -> Option<FieldNode> + Send>,
    pub set_focus: Box<dyn Fn(Hwnd, u64) -> bool + Send>,
    pub top_at: Box<dyn Fn(i32, i32) -> Hwnd + Send>,
}

impl FieldHooks for EngineHooks {
    fn focus(&mut self, scope: &Scope, field: &FieldTarget) -> Result<Focus, String> {
        let hwnd = scope.window.unwrap_or(0) as Hwnd;
        let Some(r) = field.r else {
            return Ok(Focus::ClickFirst);
        };
        let node = (self.node)(hwnd, r).ok_or("the field is gone")?;
        if node.password {
            return Err("that is a password field".into());
        }
        if node.focused {
            return Ok(Focus::Ready);
        }
        // UIA focus first; a click on the field when the app ignores it.
        if (self.set_focus)(hwnd, r) && (self.node)(hwnd, r).is_some_and(|n| n.focused) {
            Ok(Focus::Ready)
        } else {
            Ok(Focus::ClickFirst)
        }
    }

    fn read(&mut self, scope: &Scope, field: &FieldTarget) -> Option<String> {
        let hwnd = scope.window.unwrap_or(0) as Hwnd;
        let node = (self.node)(hwnd, field.r?)?;
        if node.password { None } else { node.value }
    }

    fn point_ok(&mut self, scope: &Scope, at: (i32, i32)) -> Result<(), String> {
        let top = (self.top_at)(at.0, at.1);
        if win32::is_own_ui_window(top) {
            return Err("that point is over one of skyclimb's own windows".into());
        }
        let want = scope.window.unwrap_or(0) as Hwnd;
        if want != 0 && top != want && win32::window_pid(top) != win32::window_pid(want) {
            return Err("that point is over another window".into());
        }
        Ok(())
    }
}

/// The engine's runtime, once `start_global` ran.
static REFLEX: std::sync::OnceLock<Arc<Reflex>> = std::sync::OnceLock::new();

/// Capture-to-input timing: the runtime time of the newest frame and of the tick reading it (with
/// the instant of that tick), and the last samples of "input sent minus frame captured", in us.
struct Timing {
    frame_us: u64,
    tick_us: u64,
    tick_at: Option<Instant>,
    lat_us: std::collections::VecDeque<u64>,
}
static TIMING: std::sync::Mutex<Timing> = std::sync::Mutex::new(Timing {
    frame_us: 0,
    tick_us: 0,
    tick_at: None,
    lat_us: std::collections::VecDeque::new(),
});

/// Sensors that note each tick's frame time for [`Timed`].
struct Stamped<S>(S);

impl<S: skyclimb_reflex::sense::Sensors> skyclimb_reflex::sense::Sensors for Stamped<S> {
    fn caps(&self) -> Caps {
        self.0.caps()
    }
    fn begin(&mut self, now_us: u64) {
        self.0.begin(now_us);
        if let Ok(mut t) = TIMING.lock() {
            t.frame_us = self.0.frame_us();
            t.tick_us = now_us;
            t.tick_at = Some(Instant::now());
        }
    }
    fn frame_us(&self) -> u64 {
        self.0.frame_us()
    }
    fn scope(&mut self, s: &Scope) -> skyclimb_reflex::sense::ScopeState {
        self.0.scope(s)
    }
    fn element(&mut self, s: &Scope, q: &skyclimb_reflex::lang::ElemRef) -> Option<skyclimb_reflex::value::Thing> {
        self.0.element(s, q)
    }
    fn dialog(&mut self, s: &Scope, title: &str) -> Option<skyclimb_reflex::value::Thing> {
        self.0.dialog(s, title)
    }
    fn text_in(&mut self, s: &Scope, r: Rect) -> Option<String> {
        self.0.text_in(s, r)
    }
    fn blobs(&mut self, s: &Scope, color: u32, tol: u32, r: Rect, min: u32) -> Vec<skyclimb_reflex::value::Thing> {
        self.0.blobs(s, color, tol, r, min)
    }
    fn things_in(&mut self, s: &Scope, r: Rect) -> Vec<skyclimb_reflex::value::Thing> {
        self.0.things_in(s, r)
    }
    fn pixels(&mut self, s: &Scope, r: Rect) -> Option<Vec<u32>> {
        self.0.pixels(s, r)
    }
    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.0.pointer()
    }
    fn key_down(&mut self, key: &str) -> Option<bool> {
        self.0.key_down(key)
    }
    fn user_input_ago_ms(&mut self) -> Option<u64> {
        self.0.user_input_ago_ms()
    }
    fn clock(&mut self) -> (u32, u32, u32) {
        self.0.clock()
    }
}

/// An actuator that records, for each action, the time from the frame it was decided on to the
/// input being sent.
struct Timed<A>(A);

impl<A: skyclimb_reflex::act::Actuator> skyclimb_reflex::act::Actuator for Timed<A> {
    fn act(&mut self, scope: &Scope, a: &skyclimb_reflex::act::Act) -> Result<(), skyclimb_reflex::act::ActError> {
        let r = self.0.act(scope, a);
        if r.is_ok()
            && let Ok(mut t) = TIMING.lock()
            && let Some(at) = t.tick_at
            && t.frame_us > 0
        {
            let now = t.tick_us + at.elapsed().as_micros() as u64;
            let lat = now.saturating_sub(t.frame_us);
            t.lat_us.push_back(lat);
            if t.lat_us.len() > 2000 {
                t.lat_us.pop_front();
            }
        }
        r
    }
}

/// Whether the user's latest real input conflicts with a watch: a key while a watched window is
/// in front (the program's keys would mix with the user's), or a click, wheel, touch or the pointer
/// inside a watched window. Typing in another window does not count here: the program then pauses
/// because its window is not in front, and never takes the focus back. Moving the mouse elsewhere
/// does not count at all.
pub fn conflicts(kind: skyclimb_input::ActivityKind, watched_in_front: bool, pointer_in_watched: bool) -> bool {
    use skyclimb_input::ActivityKind as K;
    match kind {
        K::Keyboard => watched_in_front,
        K::MouseMove | K::MouseButton | K::MouseWheel | K::Touch => pointer_in_watched,
    }
}

/// "capture to input: p50 X ms, p90 Y ms, max Z ms over N actions", or None before any action.
pub fn latency_line() -> Option<String> {
    let t = TIMING.lock().ok()?;
    if t.lat_us.is_empty() {
        return None;
    }
    let mut v: Vec<u64> = t.lat_us.iter().copied().collect();
    v.sort_unstable();
    let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize] as f64 / 1000.0;
    Some(format!(
        "capture to input: p50 {:.1} ms, p90 {:.1} ms, max {:.1} ms over {} actions",
        q(0.5),
        q(0.9),
        q(1.0),
        v.len()
    ))
}

/// Windows with an armed program, for the feeder's UI Automation re-reads.
static ARMED: std::sync::Mutex<Vec<Hwnd>> = std::sync::Mutex::new(Vec::new());

pub fn get() -> Option<&'static Arc<Reflex>> {
    REFLEX.get()
}

/// Limits from the environment (INTEGRATION.md, section 8). Outside bypass, the user's own input
/// cancels an injecting program instead of pausing it.
pub fn limits() -> Limits {
    let mut l = Limits::default();
    let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok());
    if let Some(v) = num("SKYCLIMB_REFLEX_HZ") {
        l.tick_hz = (v as u32).clamp(1, l.max_tick_hz);
    }
    if let Some(v) = num("SKYCLIMB_REFLEX_PROGRAMS") {
        l.max_programs = (v as usize).clamp(1, 32);
    }
    if let Some(v) = num("SKYCLIMB_REFLEX_LIFE") {
        // Seconds.
        l.default_life_ms = (v * 1000).clamp(1000, l.max_life_ms);
    }
    if let Some(v) = num("SKYCLIMB_REFLEX_QUIET_MS") {
        l.quiet_ms = v.clamp(200, 10_000);
    }
    if !crate::keys::bypass_on() {
        l.on_user_input = skyclimb_reflex::program::UserPolicy::Cancel;
    }
    l
}

/// Starts the runtime and its scene feeder (off with SKYCLIMB_REFLEX=off).
pub fn start_global(
    engine: Arc<std::sync::Mutex<crate::act::Engine>>,
    inj: skyclimb_input::Injector,
    stop: skyclimb_input::StopSignal,
    activity: Option<skyclimb_input::takeover::ActivityHandle>,
    caption: impl Fn(&str) + Send + Sync + 'static,
) {
    if std::env::var("SKYCLIMB_REFLEX").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
        return;
    }
    let hooks = EngineHooks {
        node: {
            let engine = engine.clone();
            Box::new(move |hwnd, r| field_node(&engine, hwnd, r))
        },
        // Fields are focused by a click through the gated injector, never by a UI Automation call.
        set_focus: Box::new(|_, _| false),
        top_at: Box::new(|x, y| win32::root_of(win32::window_from_point(x, y))),
    };
    let live = crate::screen::live().map(|live| {
        // Values the store has not seen change lately are read again through the UIA worker.
        let e2 = engine.clone();
        live.set_value_reader(Some(Arc::new(move |n: u32, r: u64| {
            let h = {
                let mut e = e2.try_lock().ok()?;
                e.session.win(&format!("w{n}")).ok()?.id.hwnd
            };
            field_node(&e2, h, r).map(|f| skyclimb_perceive::live::ValueRead {
                value: if f.password { None } else { f.value },
                password: f.password,
                focused: f.focused,
            })
        })));
        let act2 = activity.clone();
        let sense = skyclimb_reflex::perceive::EngineSense {
            pointer: Some(Box::new(win32::cursor_pos)),
            key: None,
            // Only input that conflicts with a watch pauses it (see `conflicts`): the user working
            // in another window or on another monitor does not.
            user_input_ago_ms: Some(Box::new(move || {
                let u = act2.as_ref().and_then(|a| a.last_user_input())?;
                let armed: Vec<Hwnd> = ARMED.lock().map(|a| a.clone()).unwrap_or_default();
                let fg = win32::root_of(win32::foreground());
                let pointer = win32::cursor_pos();
                let inside = pointer.is_some_and(|(x, y)| {
                    armed
                        .iter()
                        .filter_map(|&h| win32::window_rect(h))
                        .any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
                });
                conflicts(u.kind, armed.contains(&fg), inside).then(|| u.ago().as_millis() as u64)
            })),
            clock: Some(Box::new(|| {
                let (h, m, s) = win32::local_hms();
                (h as u32, m as u32, s as u32)
            })),
        };
        (live, sense)
    });
    let r = Arc::new(Reflex::start_with(limits(), inj, stop, hooks, caption, live));
    if REFLEX.set(r.clone()).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("skyclimb-reflex-feed".into())
        .spawn(move || feeder(r, engine, activity));
}

/// The field behind ref `r` of window `hwnd`, read live through the UIA worker. The engine is held
/// only to find the ref's key. None when busy, gone, or the password flag cannot be read.
fn field_node(engine: &std::sync::Mutex<crate::act::Engine>, hwnd: Hwnd, r: u64) -> Option<FieldNode> {
    let (key, worker) = {
        let t = Instant::now();
        let mut e = loop {
            match engine.try_lock() {
                Ok(e) => break e,
                Err(std::sync::TryLockError::WouldBlock) if t.elapsed().as_millis() < 1000 => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(_) => return None,
            }
        };
        let w = e.session.by_hwnd(hwnd)?;
        let key = match w.refs.lookup(r) {
            crate::session::Lookup::Live(k) => k.clone(),
            _ => return None,
        };
        (key, e.worker.clone())
    };
    let mut l = crate::link::lock(&worker).ok()?;
    let n = l.resolve_live(hwnd, &key, std::time::Duration::from_millis(300)).ok()??;
    Some(FieldNode {
        password: n.password,
        focused: n.focused,
        value: n.value,
    })
}

/// Arms or runs a `watch` command for window `scope_window` (wN or cN).
pub fn command(value: &str, scope: impl FnOnce() -> Result<(Scope, Hwnd), String>) -> Result<String, String> {
    let r = get().ok_or("reflex programs are off (SKYCLIMB_REFLEX=off)")?;
    let mut armed_on = None;
    // `runner ...`: a runner game (Chrome's dinosaur): the engine finds it and writes the rule.
    if let Some(args) = value.trim().strip_prefix("runner") {
        let (s, h) = scope()?;
        let prog = runner_program(h, args)?;
        let mut out = r.rt.arm(&prog, s).map(|a| a.line)?;
        if let Ok(g) = RUNNER_AT.lock()
            && let Some((d, sc, tl)) = *g
        {
            out.push_str(&format!(
                " (runner: T-rex at {},{} {}x{}, scale {sc:.2}, tolerance {tl})",
                d[0],
                d[1],
                d[2] - d[0],
                d[3] - d[1]
            ));
        }
        if let Ok(mut a) = ARMED.lock()
            && !a.contains(&h)
        {
            a.push(h);
        }
        return Ok(out);
    }
    let out = r.rt.command(value, || {
        let (s, h) = scope()?;
        armed_on = Some(h);
        Ok(s)
    })?;
    if let Some(h) = armed_on
        && let Ok(mut a) = ARMED.lock()
        && !a.contains(&h)
    {
        a.push(h);
    }
    Ok(out)
}

/// End reports waiting for the model, as note lines.
pub fn take_reports() -> Vec<String> {
    get().map(|r| r.rt.take_reports()).unwrap_or_default()
}

/// Ends every program (the user's stop).
pub fn stop_all() {
    if let Some(r) = get() {
        r.rt.stop_all();
    }
}

/// Publishes a scene at about 60 Hz while programs run, from the screen store, and re-reads the
/// armed windows through UI Automation every 150 ms so `value`, `enabled` and `exists` stay fresh
/// (when no tool call holds the engine). Idle (no program): one check every 50 ms.
fn feeder(r: Arc<Reflex>, engine: Arc<std::sync::Mutex<crate::act::Engine>>, activity: Option<skyclimb_input::takeover::ActivityHandle>) {
    let mut last_read = Instant::now();
    let mut idle_pub = Instant::now() - std::time::Duration::from_secs(1);
    loop {
        if r.rt.running() == 0 {
            if let Ok(mut a) = ARMED.lock() {
                a.clear();
            }
            // A scene now and then while idle, so a program being armed sees what can be sensed.
            if idle_pub.elapsed().as_millis() >= 250 {
                idle_pub = Instant::now();
                if !r.store
                    && let Some(scene) = crate::screen::with_store(|st, w| scene_from_store(st, w, None, None, None, (0, 0, 0)))
                {
                    r.publish(scene);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            continue;
        }
        if last_read.elapsed().as_millis() >= 150 {
            last_read = Instant::now();
            let wins: Vec<Hwnd> = ARMED.lock().map(|a| a.clone()).unwrap_or_default();
            for h in wins {
                refresh(&engine, h);
            }
        }
        if r.store {
            // The store's live layer pokes the runtime itself.
            std::thread::sleep(std::time::Duration::from_millis(16));
            continue;
        }
        let user = activity
            .as_ref()
            .and_then(|a| a.last_user_input())
            .map(|u| r.now_us().saturating_sub(u.ago().as_micros() as u64));
        let (h, m, s) = win32::local_hms();
        let clock = (h as u32, m as u32, s as u32);
        if let Some(scene) = crate::screen::with_store(|st, w| scene_from_store(st, w, None, None, user, clock)) {
            r.publish(scene);
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
}

impl crate::act::Engine {
    /// The scope of a program armed on `wN` or a picture `cN`. Never skyclimb's own windows, never
    /// a display picture, never a stale one.
    pub fn reflex_scope(&mut self, name: &str) -> Result<(Scope, Hwnd), String> {
        let name = name.trim();
        if name.starts_with('c') {
            let c = crate::extras::vision::lookup(name)?;
            if c.hwnd == 0 {
                return Err("watch a window or a window picture, not a whole display".into());
            }
            if c.at.elapsed() > std::time::Duration::from_secs(120) {
                return Err(format!("c{} is {} s old; take a new picture first", c.id, c.at.elapsed().as_secs()));
            }
            if win32::is_own_ui_window(c.hwnd) {
                return Err("that is one of skyclimb's own windows".into());
            }
            return Ok((scope_for(0, c.hwnd, Some(&c)), c.hwnd));
        }
        let w = self.session.win(name)?;
        if !w.id.alive() {
            return Err(format!("{name} is gone: call windows"));
        }
        let (n, h) = (w.n, w.id.hwnd);
        if win32::is_own_ui_window(h) {
            return Err("that is one of skyclimb's own windows".into());
        }
        Ok((scope_for(n, h, None), h))
    }
}

/// A fresh UI Automation read of a watched window, fed to the store (refs stay as they are). The
/// engine is held only to find the window and to assign refs, never during the read.
fn refresh(engine: &std::sync::Mutex<crate::act::Engine>, h: Hwnd) {
    let worker = {
        let Ok(mut e) = engine.try_lock() else { return };
        if e.session.by_hwnd(h).is_none() {
            return;
        }
        e.worker.clone()
    };
    let acq = {
        let Ok(mut l) = crate::link::lock(&worker) else { return };
        match crate::act::read(&mut l, h, Vec::new()) {
            Ok(a) => a,
            Err(_) => return,
        }
    };
    let lines = crate::outline::lines(&acq.nodes);
    let complete = !acq.partial;
    let Ok(mut e) = engine.try_lock() else { return };
    let Some(w) = e.session.by_hwnd(h) else { return };
    let n = w.n;
    let (refs, _) = w.refs.assign(&lines, complete);
    drop(e);
    crate::screen::feed_read(n, h, &lines, &refs, &acq.nodes, complete);
}

/// Where a runner game sits in a window picture: the T-rex's box and the scale (game pixels to
/// screen pixels), found by contrast against the picture's most common colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Runner {
    /// The T-rex: left, top, right, bottom (exclusive), picture pixels.
    pub dino: [i32; 4],
    pub scale: f64,
    /// Colour tolerance for "stands out from the background": half the T-rex's contrast (the
    /// dark theme draws #535353 on #202124, only ~50 apart; the light one ~160).
    pub tol: u32,
}

/// Finds the ground line (the row with the most pixels that stand out) and, standing on it, the
/// leftmost figure 30 to 160 pixels tall: the T-rex. `px` is B, G, R, X per pixel, top down.
pub fn find_runner(w: i32, h: i32, px: &[u8]) -> Option<Runner> {
    let at = |x: i32, y: i32| -> u32 {
        let i = ((y * w + x) * 4) as usize;
        (px[i + 2] as u32) << 16 | (px[i + 1] as u32) << 8 | px[i] as u32
    };
    let bg = skyclimb_reflex::sense::dominant((0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| at(x, y)));
    let ink = |x: i32, y: i32| !skyclimb_reflex::sense::color_near(at(x, y), bg, 20);
    // Ground candidates: rows with a long stretch of ink, longest first (window borders and
    // toolbars are long too: the first row with a T-rex standing on it wins).
    let mut rows: Vec<(i32, i32)> = Vec::new();
    let mut starts: std::collections::HashMap<i32, i32> = std::collections::HashMap::new();
    for y in 0..h {
        let (mut run, mut longest) = (0, 0);
        for x in 0..w {
            if ink(x, y) {
                run += 1;
                if run > longest {
                    longest = run;
                    starts.insert(y, x + 1 - run);
                }
            } else if run > 0 && x + 1 < w && ink(x + 1, y) {
                // Bumps in the line: a one-pixel gap does not end it.
            } else {
                run = 0;
            }
        }
        if longest >= 200 {
            rows.push((longest, y));
        }
    }
    rows.sort_by_key(|&(l, y)| (std::cmp::Reverse(l), y));
    if std::env::var_os("SKYCLIMB_RUNNER_DEBUG").is_some() {
        eprintln!(
            "runner: {w}x{h} bg #{bg:06x}, {} rows: {:?}",
            rows.len(),
            rows.iter().filter(|r| r.0 < w).take(12).collect::<Vec<_>>()
        );
        // A coarse map of where ink is (one character per 25x20 pixels).
        for cy in 0..h / 20 {
            let line: String = (0..w / 25)
                .map(|cx| {
                    let n = (0..20)
                        .flat_map(|dy| (0..25).map(move |dx| (cx * 25 + dx, cy * 20 + dy)))
                        .filter(|&(x, y)| ink(x, y))
                        .count();
                    match n {
                        0 => '.',
                        1..=50 => ':',
                        51..=250 => '+',
                        _ => '#',
                    }
                })
                .collect();
            eprintln!("runner map {line}");
        }
    }
    let mut found = rows
        .iter()
        .find_map(|&(len, g)| dino_on(w, g, starts.get(&g).copied().unwrap_or(0), len, &ink))?;
    // The T-rex's contrast: the farthest colour from the background inside its box.
    let [l, t, r, b] = found.dino;
    let diff = |c: u32| {
        let ch = |k: u32| ((c >> k) & 0xff).abs_diff((bg >> k) & 0xff);
        ch(16).max(ch(8)).max(ch(0))
    };
    let contrast = (t..b)
        .flat_map(|y| (l..r).map(move |x| (x, y)))
        .map(|(x, y)| diff(at(x, y)))
        .max()
        .unwrap_or(60);
    found.tol = (contrast / 2).clamp(16, 80);
    Some(found)
}

/// The leftmost figure 30 to 160 pixels tall standing on ground row `g`.
fn dino_on(w: i32, g: i32, start: i32, len: i32, ink: &dyn Fn(i32, i32) -> bool) -> Option<Runner> {
    // A column's ink standing on the ground: its lowest ink within 12 rows above the ground, then
    // upward while ink continues (gaps of up to 3 rows: the eye, the legs).
    let top_of = |x: i32| -> Option<(i32, i32)> {
        let bottom = (1..=12).map(|d| g - d).find(|&y| y >= 0 && ink(x, y))?;
        let (mut top, mut gap, mut y) = (bottom, 0, bottom - 1);
        while y >= 0 && gap <= 3 && bottom - y <= 170 {
            if ink(x, y) {
                top = y;
                gap = 0;
            } else {
                gap += 1;
            }
            y -= 1;
        }
        Some((top, bottom))
    };
    let mut x = 0;
    while x < w {
        let Some((t0, b0)) = top_of(x) else {
            x += 1;
            continue;
        };
        let (l, mut r, mut t, mut b) = (x, x, t0, b0);
        let mut gap = 0;
        let mut xx = x + 1;
        while xx < w && gap < 3 {
            match top_of(xx) {
                Some((tt, bb)) => {
                    gap = 0;
                    r = xx;
                    t = t.min(tt);
                    b = b.max(bb);
                }
                None => gap += 1,
            }
            xx += 1;
        }
        let height = b - t + 1;
        let width = r - l + 1;
        // The T-rex is about as wide as tall (44x47); tabs and labels are much wider.
        // It stands near the line's left end (50 of 600 game pixels in), not out among the cacti.
        if (30..=160).contains(&height) && g - b <= 12 && width * 10 >= height * 6 && width * 10 <= height * 16 && l <= start + len / 5 {
            return Some(Runner {
                dino: [l, t, r + 1, b + 1],
                scale: height as f64 / 47.0,
                tol: 0,
            });
        }
        // Not the T-rex (a window border, a label, a cactus ahead): look further right.
        x = xx;
    }
    None
}

/// The runner rule for a T-rex at `d` (screen pixels) and `s` screen pixels per game pixel: what
/// stands out from the background in a low row ahead (cacti, low birds) is jumped, held while it
/// is close; a bird at head height alone is ducked under. Distances grow with measured speed.
pub fn runner_rule(d: [i32; 4], s: f64, tol: u32, life: &str, restart: bool) -> String {
    let px = |v: f64| (v * s).round() as i32;
    // The T-rex is 44 game pixels wide; the seen box can stop short at a gap between its legs.
    let d = [d[0], d[1], d[2].max(d[0] + px(44.0)), d[3]];
    let front = d[2] - px(8.0);
    let x1 = d[2] + px(18.0);
    let w = px(500.0);
    let bottom = d[3];
    let v0 = px(360.0);
    let m = (6.0 * s * s).round().max(4.0) as i32;
    // air: the T-rex in the air (ink above a standing T-rex's head, over its body). feet:
    // anything at foot level from behind the T-rex to just ahead of it. Once in the air with
    // nothing under or just ahead, Down drops it fast (the game's speed drop), so it is back on the
    // ground in time for a close next obstacle at top speed. over: the "GAME OVER" letters, in a
    // band above where any obstacle flies (pixels only: no reading needed); every play rule waits
    // while it shows, so a frozen screen does not keep pressing.
    let (gx, gy) = (d[0] - px(50.0), bottom - px(140.0));
    let mut p = format!(
        "program dino for {life} rate 40\n\
         var start = 0\n\
         let o = blob(bg {tol} in {x1},{yl},{w},{hl} leftmost min {m})\n\
         let p = blob(bg {tol} in {x1},{yh},{w},{hh} leftmost min {m})\n\
         let air = blob(bg {tol} in {tx},{ty},{tw},{th} min {m})\n\
         let feet = blob(bg {tol} in {ux},{uy},{uw},{uh} min {m})\n\
         let near = blob(bg {tol} in {x1},{yl},{nw},{hl} leftmost min {m})\n\
         let over = blob(bg {tol} in {ox},{oy},{ow},{oh} min 4)\n\
         when o and not over and not air and o.left < {front} + 0.16 * min(max(abs(o.vx), 0.85 * {est}), 1.2 * {est}) do hold space for 150ms every 250ms\n\
         when t - start > 38 and p and not o and not over and abs(p.vx) > {vb} and p.left < {front} + 0.16 * max(abs(p.vx), {v0}) do hold down for 550ms every 600ms\n\
         when t - start > 50 and air and not feet and not over and not (near and near.left < {front} + 0.18 * max(abs(near.vx), {v0})) do hold down\n\
         after 300ms do press space",
        yl = bottom - px(22.0),
        hl = px(18.0),
        yh = bottom - px(44.0),
        hh = px(16.0),
        tx = d[0] + px(6.0),
        ty = bottom - px(140.0),
        tw = (d[2] - d[0] - px(12.0)).max(4),
        // Up to 7 game pixels above a standing head: a drawn T-rex is not exactly 47 tall.
        th = px(84.0),
        ux = d[0] - px(10.0),
        uy = bottom - px(12.0),
        uw = d[2] - d[0] + px(30.0),
        uh = px(10.0),
        nw = px(160.0),
        // Birds come from speed 8.5 (less 0.8 for the slow ones): anything slower is not one.
        vb = px(7.5 * 60.0),
        // The game's speed from how long this game has run (6 at the start, +0.06 a second, to
        // 13), in screen pixels a second: a check on a measured speed that can jump.
        est = format!("{} * min(13, 6 + 0.06 * (t - start))", 60.0 * s),
        ox = gx + px(215.0),
        oy = gy + px(42.0),
        ow = px(170.0),
        oh = px(6.0),
    );
    let score = format!("text({},{},{},{})", gx + px(480.0), gy, px(120.0), px(25.0));
    // Tuning on a real page: jumps without the in-the-air check.
    if std::env::var_os("SKYCLIMB_RUNNER_NOAIR").is_some() {
        p = p.replace("when o and not over and not air and", "when o and not over and");
    }
    // Tuning on a real page: hold Space this long for a jump.
    if let Ok(v) = std::env::var("SKYCLIMB_RUNNER_HOLD") {
        p = p.replace("hold space for 150ms", &format!("hold space for {}ms", v.trim()));
    }
    // Tuning on a real page: without the speed drop.
    if std::env::var_os("SKYCLIMB_RUNNER_NODROP").is_some() {
        p = p
            .lines()
            .filter(|l| !l.starts_with("when t - start > 50 and air"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    // A trace of what the rules saw when they acted, for tuning on a real page.
    if std::env::var_os("SKYCLIMB_RUNNER_TRACE").is_some() {
        p = p
            .replace("var start = 0", "var start = 0\nvar jd = 0\nvar jv = 0\nvar jw = 0\nvar jt = 0\nvar jd2 = 0\nvar jt2 = 0")
            .replace(
                "do hold space for 150ms every 250ms",
                &format!("do set jd2 = jd, set jt2 = jt, set jd = o.left - {front}, set jv = o.vx, set jw = o.w, set jt = t - start, hold space for 150ms every 250ms"),
            )

            .replace("do hold down for 550ms every 600ms", "do hold down for 550ms, note 'K {p.left} {p.vx}' every 600ms")
;
    }
    // How long each game lasted: the score follows from it (the game's speed rises by a set
    // amount a frame), when the score's pixel font does not read.
    if restart {
        p.push_str(&format!(
            "\non over do note 'game over after {{t - start}} s, score {{{score}}}', wait 1300ms, press space, set start = t\n\
             when over do press space every 2500ms"
        ));
    } else {
        p.push_str(&format!("\non over do wake 'game over after {{t - start}} s, score {{{score}}}'"));
    }
    if std::env::var_os("SKYCLIMB_RUNNER_TRACE").is_some() {
        p = p.replace(
            "note 'game over after {t - start} s",
            "note 'game over after {t - start} s, last jumps at {jt2} s gap {jd2}, at {jt} s gap {jd} vx {jv} w {jw}",
        );
    }
    p
}

/// The last runner found: the T-rex's box (screen) and the scale, for the arm reply.
static RUNNER_AT: std::sync::Mutex<Option<([i32; 4], f64, u32)>> = std::sync::Mutex::new(None);

/// The pixels of screen rect `r` as the display shows them: from the screen store's own capture
/// (desktop duplication, which has GPU overlays such as Chrome's canvas; a GDI copy of the screen
/// can miss them), else a GDI copy.
fn screen_pixels(r: [i32; 4]) -> Result<crate::png::Bitmap, String> {
    if let Some(live) = crate::screen::live() {
        let rect = skyclimb_perceive::Rect {
            x: r[0],
            y: r[1],
            w: r[2] - r[0],
            h: r[3] - r[1],
        };
        let watch = live.watch_region(skyclimb_perceive::RegionSpec::screen(rect).with_pixels());
        let until = Instant::now() + std::time::Duration::from_millis(1500);
        while Instant::now() < until {
            // The second evaluation: the first may come from before the region was armed.
            if let Some(f) = watch.features()
                && f.evals >= 2
                && let Some(px) = &f.pixels
                && px.len() == (rect.w * rect.h) as usize
            {
                let mut b = crate::png::Bitmap::new(rect.w as u32, rect.h as u32);
                for (i, &c) in px.iter().enumerate() {
                    b.px[i * 4] = c as u8;
                    b.px[i * 4 + 1] = (c >> 8) as u8;
                    b.px[i * 4 + 2] = (c >> 16) as u8;
                }
                return Ok(b);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    if std::env::var_os("SKYCLIMB_RUNNER_DEBUG").is_some() {
        eprintln!("runner: GDI copy (no store frame)");
    }
    crate::sys::capture::screen(r)
}

/// `runner [restart] [for DUR]`: finds the game in window `h` (its own picture, nothing on top of
/// it) and gives the rule.
pub fn runner_program(h: Hwnd, args: &str) -> Result<String, String> {
    let restart = args.split_whitespace().any(|w| w == "restart");
    let life = args
        .split_whitespace()
        .skip_while(|w| *w != "for")
        .nth(1)
        .unwrap_or("10m")
        .to_string();
    // A window just shown may not have drawn yet: a few tries.
    // A box seen in two pictures (not necessarily in a row: a page in its start animation, or a
    // window picture that is briefly stale, can show another layout in between).
    let mut seen: Vec<Runner> = Vec::new();
    let mut found_at = None;
    for _ in 0..20 {
        // What the screen shows (the store's capture, the same pixels the rule will sense).
        let r = win32::window_rect(h).ok_or("that window has no rect")?;
        let bmp = screen_pixels(r)?;
        if let Some(f) = find_runner(bmp.w as i32, bmp.h as i32, &bmp.px) {
            if std::env::var_os("SKYCLIMB_RUNNER_DEBUG").is_some() {
                eprintln!("runner: saw {:?}", f.dino);
            }
            if seen
                .iter()
                .any(|g| f.dino.iter().zip(g.dino.iter()).all(|(a, b)| (a - b).abs() <= 3))
            {
                found_at = Some((r, f));
                break;
            }
            seen.push(f);
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let (r, found) = found_at.ok_or("no runner game found in that window: the T-rex standing on a ground line")?;
    if std::env::var_os("SKYCLIMB_RUNNER_DEBUG").is_some() {
        // The game area, 3x3 pixels a character, for tuning on a real page.
        let (_, bmp) = crate::sys::capture::window(h)?;
        let (w, hh) = (bmp.w as i32, bmp.h as i32);
        let at = |x: i32, y: i32| -> u32 {
            let i = ((y * w + x) * 4) as usize;
            (bmp.px[i + 2] as u32) << 16 | (bmp.px[i + 1] as u32) << 8 | bmp.px[i] as u32
        };
        let bg = at(2, hh - 3);
        let [l, t, _, b] = found.dino;
        eprintln!("runner box {:?} bg #{bg:06x} tol {}", found.dino, found.tol);
        let my = (found.dino[1] + found.dino[3]) / 2;
        let row: Vec<String> = ((found.dino[0] - 4)..(found.dino[2] + 4))
            .step_by(2)
            .map(|x| format!("{:06x}", at(x, my)))
            .collect();
        eprintln!("runner row {my}: {}", row.join(" "));
        for y in ((b - 150).max(0)..(b + 60).min(hh)).step_by(3) {
            let line: String = ((l - 60).max(0)..(l + 600).min(w))
                .step_by(3)
                .map(|x| {
                    if skyclimb_reflex::sense::color_near(at(x, y), bg, found.tol) {
                        '.'
                    } else {
                        '#'
                    }
                })
                .collect();
            eprintln!("runner fine {y:4} {line}");
        }
        let _ = t;
    }
    let d = [
        found.dino[0] + r[0],
        found.dino[1] + r[1],
        found.dino[2] + r[0],
        found.dino[3] + r[1],
    ];
    RUNNER_AT.lock().map(|mut g| *g = Some((d, found.scale, found.tol))).ok();
    Ok(runner_rule(d, found.scale, found.tol, &life, restart))
}

#[cfg(test)]
mod runner_tests {
    use super::*;

    #[test]
    fn only_conflicting_input_pauses_a_watch() {
        use skyclimb_input::ActivityKind as K;
        // Typing in the watched window, or touching it with the pointer: pause.
        assert!(conflicts(K::Keyboard, true, false));
        assert!(conflicts(K::MouseButton, false, true));
        assert!(conflicts(K::MouseWheel, false, true));
        assert!(conflicts(K::MouseMove, true, true));
        assert!(conflicts(K::Touch, false, true));
        // Working elsewhere (another window in front, the pointer outside): no pause from input.
        assert!(!conflicts(K::Keyboard, false, false));
        assert!(!conflicts(K::Keyboard, false, true));
        assert!(!conflicts(K::MouseMove, true, false));
        assert!(!conflicts(K::MouseButton, true, false));
        assert!(!conflicts(K::MouseWheel, false, false));
    }

    #[test]
    fn the_t_rex_is_found_on_its_ground_line() {
        let (w, h) = (600, 150);
        let mut px = vec![0xf7u8; (w * h * 4) as usize];
        let mut ink = |x0: i32, y0: i32, x1: i32, y1: i32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 3].copy_from_slice(&[0x53, 0x53, 0x53]);
                }
            }
        };
        ink(0, 139, 600, 140); // ground
        ink(50, 93, 94, 140); // T-rex 44x47
        ink(300, 105, 317, 140); // a cactus
        ink(450, 5, 590, 18); // score
        let r = find_runner(w, h, &px).unwrap();
        assert_eq!(r.dino, [50, 93, 94, 139]);
        assert!((r.scale - 46.0 / 47.0).abs() < 0.05);
        // #535353 on #f7f7f7: contrast 164, half of it capped at 80.
        assert_eq!(r.tol, 80);
        let p = runner_rule([1000, 500, 1044, 547], 1.0, 60, "3m", true);
        assert!(p.contains("blob(bg 60 in 1062,525,500,18"), "{p}");
        assert!(skyclimb_reflex::lang::parse(&p).is_ok(), "{p}");
    }
}
