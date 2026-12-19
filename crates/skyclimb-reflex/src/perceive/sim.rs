//! Programs against the real screen store, in real time. A scripted [`World`] from the simulator
//! is drawn into synthetic frames (its sprites as filled boxes) and its windows and elements are
//! fed to the store as UI Automation events, the way the engine will feed them. Frames go through
//! the store's [`Pipeline`] (watched regions, sprites, the slow pass on its own thread, here with
//! an OCR stand-in that takes `slow_ocr_ms` per read), the store wakes the reflex [`Runtime`]
//! through [`connect`], the runtime reads [`StoreSensors`], and its actions reach the world.
//!
//! Latency is measured on the wall clock:
//! - screen to input: from the moment the change was on screen (the capture time of the first
//!   frame showing it, or the time the UIA event was fed) to the action leaving the runtime;
//! - change to input: from the moment the world made the reaction due, which adds the wait for
//!   the next frame (up to one frame period).

use super::{EngineSense, StoreSensors, connect};
use crate::act::{Act, ActError, Actuator};
use crate::program::Limits;
use crate::runtime::{Hooks, Runtime};
use crate::sense::{Element, Scene, Scope};
use crate::sim::{self, World};
use skyclimb_perceive::feed::{FeedEvent, UiaElement, UiaWindow};
use skyclimb_perceive::frame::{Frame, pack, tile_diff};
use skyclimb_perceive::live::LatStats;
use skyclimb_perceive::ocr::{TextReader, Word};
use skyclimb_perceive::service::Pipeline;
use skyclimb_perceive::{Live, Perceiver, Settings, Store};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type PRect = skyclimb_perceive::Rect;

fn pr(r: &crate::value::Rect) -> PRect {
    PRect::new(r.x, r.y, r.w, r.h)
}

#[derive(Clone, Debug)]
pub struct StoreSimConfig {
    pub duration: Duration,
    pub fps: u32,
    /// Time each OCR read of the store's slow pass takes (a stand-in for Windows OCR); a ticker
    /// outside the canvas changes on every frame so the slow pass always has work.
    pub slow_ocr_ms: u64,
    /// The game canvas fed to the store (sprites are tracked there).
    pub canvas: Option<crate::value::Rect>,
    pub limits: Limits,
}

impl Default for StoreSimConfig {
    fn default() -> Self {
        StoreSimConfig {
            duration: Duration::from_secs(20),
            fps: 60,
            slow_ocr_ms: 30,
            canvas: Some(crate::value::Rect::new(0, 150, 1000, 200)),
            limits: Limits::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StoreSimRun {
    pub armed: Result<String, String>,
    pub ok: bool,
    pub detail: String,
    /// Screen (frame capture or UIA event) to action, microseconds.
    pub screen_us: Vec<u64>,
    /// World change to action, microseconds.
    pub change_us: Vec<u64>,
    pub missed: usize,
    pub actions: usize,
    pub frames: u64,
    pub slow_passes: u64,
    /// The store's capture-to-features latency for watched regions.
    pub regions: LatStats,
    /// Capture-thread time per frame (regions, sprites, hand-off), median and max, microseconds.
    pub fast_p50_us: u64,
    pub fast_max_us: u64,
}

/// An OCR stand-in that takes a fixed time and reads nothing.
struct SlowOcr(Duration);

impl TextReader for SlowOcr {
    fn read(&mut self, _f: &Frame, _r: PRect, _b: &[PRect]) -> Result<Vec<Word>, String> {
        std::thread::sleep(self.0);
        Ok(Vec::new())
    }
}

struct Shared<W> {
    w: W,
    t: u64,
}

impl<W: World> Shared<W> {
    fn step(&mut self, t: u64) {
        if t > self.t {
            self.t = t;
            self.w.step(t);
        }
    }
}

struct RecActuator<W> {
    world: Arc<Mutex<Shared<W>>>,
    live: Arc<Live>,
    start: u64,
    log: Arc<Mutex<Vec<(u64, Act)>>>,
}

impl<W: World + Send> Actuator for RecActuator<W> {
    fn act(&mut self, _scope: &Scope, a: &Act) -> Result<(), ActError> {
        let t = self.live.now_us().saturating_sub(self.start);
        let mut g = self.world.lock().unwrap_or_else(|p| p.into_inner());
        g.step(t);
        let t = g.t;
        g.w.apply(t, a);
        drop(g);
        self.log.lock().unwrap_or_else(|p| p.into_inner()).push((t, a.clone()));
        Ok(())
    }
}

fn uia_window(w: &crate::sense::Window, z: u32) -> UiaWindow {
    UiaWindow {
        n: w.key as u32,
        hwnd: w.key as isize,
        pid: w.pid,
        title: w.title.clone(),
        app: "sim.exe".into(),
        rect: pr(&w.rect),
        own: w.own,
        z,
        minimized: false,
    }
}

fn uia_element(e: &Element) -> UiaElement {
    UiaElement {
        r: e.r,
        parent: None,
        role: e.role.clone(),
        name: e.name.clone(),
        value: e.value.clone(),
        rect: pr(&e.rect),
        password: e.password,
        enabled: e.enabled,
        focused: e.focused,
        toggle: e.checked.then_some(1),
        selected: false,
        expanded: None,
        offscreen: false,
    }
}

/// Feeds what changed in the world's windows and elements, as the engine's UIA events would.
/// Returns true when anything was fed.
#[derive(Default)]
struct UiaFeeder {
    windows: Vec<UiaWindow>,
    els: HashMap<u32, Vec<UiaElement>>,
}

impl UiaFeeder {
    fn feed(&mut self, p: &Mutex<Perceiver>, s: &Scene, at: u64, canvas: Option<PRect>) -> bool {
        let mut wins: Vec<&crate::sense::Window> = s.windows.iter().collect();
        wins.sort_by_key(|w| !w.front);
        let list: Vec<UiaWindow> = wins.iter().enumerate().map(|(z, w)| uia_window(w, z as u32)).collect();
        let mut fed = false;
        let mut pp = p.lock().unwrap_or_else(|e| e.into_inner());
        if list != self.windows {
            let fresh: Vec<u32> = list
                .iter()
                .filter(|w| !self.windows.iter().any(|o| o.n == w.n))
                .map(|w| w.n)
                .collect();
            pp.feed_at(FeedEvent::Windows(list.clone()), at);
            if let Some(f) = wins.iter().find(|w| w.front) {
                pp.feed_at(FeedEvent::Foreground(f.key as u32), at);
            }
            for n in fresh {
                if canvas.is_some() {
                    pp.feed_at(FeedEvent::Canvas { win: n, rect: canvas }, at);
                }
            }
            self.windows = list;
            fed = true;
        }
        for w in &self.windows {
            let now: Vec<UiaElement> = s.elements.iter().filter(|e| e.win as u32 == w.n).map(uia_element).collect();
            let old = self.els.entry(w.n).or_default();
            if *old == now {
                continue;
            }
            let same_refs = old.len() == now.len() && old.iter().zip(&now).all(|(a, b)| a.r == b.r);
            if same_refs {
                for (a, b) in old.iter().zip(&now) {
                    if a == b {
                        continue;
                    }
                    let only_value = UiaElement {
                        value: b.value.clone(),
                        ..a.clone()
                    } == *b;
                    if only_value {
                        pp.value_changed(w.n, b.r, b.value.clone(), at);
                    } else {
                        pp.feed_at(
                            FeedEvent::Changed {
                                win: w.n,
                                element: b.clone(),
                            },
                            at,
                        );
                    }
                }
            } else {
                pp.feed_at(
                    FeedEvent::Elements {
                        win: w.n,
                        elements: now.clone(),
                        complete: true,
                    },
                    at,
                );
            }
            *old = now;
            fed = true;
        }
        fed
    }
}

const W: i32 = 1000;
const H: i32 = 600;
const BG: u32 = pack(247, 247, 247);

fn render(s: &Scene, frame_no: u64, ticker: bool) -> Frame {
    let mut f = Frame::new(W, H, BG);
    for sp in &s.sprites {
        f.fill(pr(&sp.rect), sp.color | 0xff00_0000);
    }
    if ticker {
        let c = (frame_no * 37 % 200) as u8;
        f.fill(PRect::new(850, 20, 120, 24), pack(c, 40, 90));
    }
    f
}

fn pct(v: &[u64], p: f64) -> u64 {
    sim::percentile(v, p).unwrap_or(0)
}

/// Runs `program` against `world` through the real store and runtime for `cfg.duration` (or
/// until the program ends or the world is over).
pub fn run<W: World + Send + 'static>(world: W, program: &str, cfg: &StoreSimConfig) -> StoreSimRun {
    let mut p = Perceiver::new(Store::new(Settings {
        detector: false,
        ..Settings::default()
    }));
    if cfg.slow_ocr_ms > 0 {
        p.set_ocr(Some(Box::new(SlowOcr(Duration::from_millis(cfg.slow_ocr_ms)))));
    }
    let live = p.live();
    let p = Arc::new(Mutex::new(p));
    let mut pipe = Pipeline::new(0, (0, 0), p.clone());
    let start = live.now_us();
    let world = Arc::new(Mutex::new(Shared { w: world, t: 0 }));
    let log = Arc::new(Mutex::new(Vec::new()));
    let sensors = StoreSensors::new(live.clone(), EngineSense::default());
    let clock = sensors.clock();
    let act = RecActuator {
        world: world.clone(),
        live: live.clone(),
        start,
        log: log.clone(),
    };
    let mut rt = Runtime::start(cfg.limits.clone(), Box::new(sensors), Box::new(act), None, Hooks::default());
    clock.sync(rt.clock_us());
    let sub = connect(&live, rt.poke_handle());
    let canvas = cfg.canvas.as_ref().map(pr);
    let ticker = cfg.slow_ocr_ms > 0;
    let mut feeder = UiaFeeder::default();
    // The world as it starts: windows, elements and a first frame, before the program arms.
    let scene0 = world.lock().unwrap_or_else(|e| e.into_inner()).w.scene(0);
    feeder.feed(&p, &scene0, live.now_us(), canvas);
    let mut cur = render(&scene0, 0, ticker);
    pipe.frame(&cur, &Default::default(), live.now_us());
    pipe.settle(&cur, Duration::from_secs(2));
    let mut out = StoreSimRun {
        armed: rt.arm(program, sim::scope()).map(|a| a.line),
        ok: false,
        detail: String::new(),
        screen_us: Vec::new(),
        change_us: Vec::new(),
        missed: 0,
        actions: 0,
        frames: 0,
        slow_passes: 0,
        regions: LatStats::default(),
        fast_p50_us: 0,
        fast_max_us: 0,
    };
    if out.armed.is_err() {
        live.unsubscribe(sub);
        return out;
    }
    let period = 1_000_000 / cfg.fps.max(1) as u64;
    let mut next_frame = live.now_us().saturating_sub(start) + period;
    let mut frame_no = 1u64;
    // When each change was on screen: frame capture times and UIA feed times (world clock).
    let mut seen: Vec<u64> = Vec::new();
    let mut fast: Vec<u64> = Vec::new();
    let end = cfg.duration.as_micros() as u64;
    loop {
        let t = live.now_us().saturating_sub(start);
        if t > end {
            break;
        }
        let (scene, finished) = {
            let mut g = world.lock().unwrap_or_else(|e| e.into_inner());
            g.step(t);
            let t = g.t;
            (g.w.scene(t), g.w.finished())
        };
        if finished || rt.running() == 0 {
            break;
        }
        let at = live.now_us();
        if feeder.feed(&p, &scene, at, canvas) {
            seen.push(at - start);
        }
        if t >= next_frame {
            let f = render(&scene, frame_no, ticker);
            let dirty = tile_diff(&cur, &f, 16);
            cur = f;
            // DXGI hands over the frame with its dirty rects: that moment is its capture time.
            let cap = live.now_us();
            pipe.frame(&cur, &skyclimb_perceive::Update { moves: Vec::new(), dirty }, cap);
            fast.push(pipe.last_fast_us);
            seen.push(cap - start);
            out.frames += 1;
            frame_no += 1;
            next_frame += period;
            if next_frame < t {
                next_frame = t + period;
            }
        } else {
            pipe.idle(&cur);
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    rt.stop_all();
    live.unsubscribe(sub);
    rt.shutdown();
    out.slow_passes = pipe.slow_done();
    drop(pipe);
    let actions = log.lock().unwrap_or_else(|e| e.into_inner()).clone();
    out.actions = actions.len();
    let g = world.lock().unwrap_or_else(|e| e.into_inner());
    let mut responses: Vec<u64> = actions
        .iter()
        .filter(|(_, a)| !matches!(a, Act::Up(_)) || g.w.release_answers())
        .map(|(t, _)| *t)
        .collect();
    responses.sort_unstable();
    seen.sort_unstable();
    let trig = g.w.triggers();
    for (k, tr) in trig.iter().enumerate() {
        let until = trig.get(k + 1).copied().unwrap_or(u64::MAX);
        match responses.iter().find(|r| **r >= *tr && **r < until) {
            Some(r) => {
                out.change_us.push(r - tr);
                if let Some(s) = seen.iter().find(|s| **s >= *tr && **s <= *r) {
                    out.screen_us.push(r - s);
                }
            }
            None => out.missed += 1,
        }
    }
    let (ok, detail) = g.w.outcome();
    out.ok = ok;
    out.detail = detail;
    out.regions = live.latency();
    out.fast_p50_us = pct(&fast, 0.5);
    out.fast_max_us = fast.iter().max().copied().unwrap_or(0);
    out
}

/// The three synthetic sequences: a dinosaur runner with obstacles at increasing speed, a text
/// field where fire spreads, a button that becomes enabled.
pub const CASES: &[&str] = &["dino", "fire", "button"];

/// Runs one of [`CASES`] with the worked example's program.
pub fn run_case(name: &str, seed: u64, cfg: &StoreSimConfig) -> Option<StoreSimRun> {
    use crate::examples;
    Some(match name {
        "dino" => run(sim::DinoWorld::new(seed, (20.0, 0.14)), examples::DINO, cfg),
        "fire" => run(sim::FireWorld::new(seed), examples::FIRE, cfg),
        "button" => run(sim::ButtonWorld::new(seed), examples::BUTTON, cfg),
        _ => return None,
    })
}

/// One line per run, for the example binary and test output.
pub fn line(name: &str, r: &StoreSimRun) -> String {
    let ms = |v: u64| format!("{:.1}", v as f64 / 1e3);
    format!(
        "{name:<7} ok {:<5} reactions {:>3} missed {} | screen->input p50 {} p90 {} max {} ms | change->input p50 {} p90 {} ms | regions capture->features p50 {} p99 {} max {} ms over {} | capture thread p50 {} max {} ms | frames {} slow passes {} | {}",
        r.ok,
        r.screen_us.len(),
        r.missed,
        ms(pct(&r.screen_us, 0.5)),
        ms(pct(&r.screen_us, 0.9)),
        ms(r.screen_us.iter().max().copied().unwrap_or(0)),
        ms(pct(&r.change_us, 0.5)),
        ms(pct(&r.change_us, 0.9)),
        ms(r.regions.p50_us),
        ms(r.regions.p99_us),
        ms(r.regions.max_us),
        r.regions.n,
        ms(r.fast_p50_us),
        ms(r.fast_max_us),
        r.frames,
        r.slow_passes,
        r.detail
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(secs: u64) -> StoreSimConfig {
        StoreSimConfig {
            duration: Duration::from_secs(secs),
            ..StoreSimConfig::default()
        }
    }

    #[test]
    fn dino_through_the_real_store() {
        let r = run_case("dino", 3, &short(8)).unwrap();
        println!("{}", line("dino", &r));
        assert!(r.armed.is_ok(), "{:?}", r.armed);
        assert!(r.ok, "{}", r.detail);
        assert!(r.screen_us.len() >= 5 && r.missed == 0, "{}", line("dino", &r));
        // Regions stay fast while the slow pass spends 30 ms per OCR read.
        assert!(r.slow_passes > 5);
        assert!(r.regions.p50_us < 5_000, "{:?}", r.regions);
    }

    #[test]
    fn fire_through_the_real_store() {
        let r = run_case("fire", 2, &short(8)).unwrap();
        println!("{}", line("fire", &r));
        assert!(r.ok, "{}", r.detail);
        assert!(!r.screen_us.is_empty() && r.missed == 0, "{}", line("fire", &r));
    }

    #[test]
    fn button_through_the_real_store() {
        let r = run_case("button", 1, &short(8)).unwrap();
        println!("{}", line("button", &r));
        assert!(r.ok, "{}", r.detail);
        assert_eq!(r.screen_us.len(), 1, "{}", line("button", &r));
    }
}
