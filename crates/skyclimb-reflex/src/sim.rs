//! A deterministic simulator. A scripted [`World`] (a text field on fire, a dinosaur game, a
//! dialog that keeps coming back) produces scenes; a model of the sensor pipeline delivers them
//! late (frame period plus processing delay); the runtime's [`Core`] evaluates on its tick and,
//! with event wake, when a new scene arrives; actions reach the world after the injection time.
//! Everything runs on a virtual clock, so a run is the same every time for the same seed.
//!
//! Latency here means: a change in the world (the moment a reaction became due) to the action
//! that answers it leaving the runtime (SendInput time included). It does not include the
//! application's own time to draw the result.

use crate::act::{Act, ActError, Actuator};
use crate::program::{Limits, Summary};
use crate::runtime::Core;
use crate::sense::{Caps, Element, Scene, SceneSensors, Scope, Sprite, Window};
use crate::value::{Frame, Rect};
use std::sync::{Arc, Mutex};

/// Small deterministic random numbers (xorshift64*).
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// In [0, 1).
    pub fn f(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.f()
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
}

pub const S: u64 = 1_000_000;
pub const MS: u64 = 1_000;

/// A scripted application.
pub trait World {
    /// Advance to `t` (microseconds).
    fn step(&mut self, t: u64);
    /// What a perfect sensor would see at `t`.
    fn scene(&self, t: u64) -> Scene;
    /// Input arriving at `t`.
    fn apply(&mut self, t: u64, a: &Act);
    /// Times at which a reaction became due (for latency).
    fn triggers(&self) -> Vec<u64>;
    /// Success and a line of detail.
    fn outcome(&self) -> (bool, String);
    /// Capture period of the sensors this world uses: a display frame for pixels, about 1 ms for
    /// pushed UI Automation events.
    fn frame_us(&self) -> u64 {
        16_667
    }
    /// Time from capture to the scene being readable (processing, OCR, event delivery).
    fn sensor_delay_us(&self) -> u64 {
        3 * MS
    }
    /// The world is over (a crash, for instance).
    fn finished(&self) -> bool {
        false
    }
    /// A key release counts as the answer to a trigger (letting go of a held key).
    fn release_answers(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug)]
pub struct SimConfig {
    pub tick_hz: u32,
    /// Evaluate as soon as a new scene arrives, not only on the tick.
    pub event_wake: bool,
    /// SendInput and the actuator's own work.
    pub inject_us: u64,
    /// Extra time between deciding and the input landing (to model a slower loop).
    pub extra_delay_us: u64,
    pub step_us: u64,
    pub duration_us: u64,
    /// Override the world's sensor delay.
    pub sensor_delay_us: Option<u64>,
    pub limits: Limits,
}

impl Default for SimConfig {
    fn default() -> Self {
        SimConfig {
            tick_hz: 60,
            event_wake: true,
            inject_us: 300,
            extra_delay_us: 0,
            step_us: 250,
            duration_us: 60 * S,
            sensor_delay_us: None,
            limits: Limits::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SimRun {
    pub armed: Result<String, String>,
    pub ok: bool,
    pub detail: String,
    /// Change-to-action latency for each trigger that got an answer.
    pub latencies_us: Vec<u64>,
    pub missed: usize,
    pub actions: Vec<(u64, Act)>,
    pub summary: Option<Summary>,
    /// Real CPU time of each evaluation (all programs), nanoseconds.
    pub eval_ns: Vec<u64>,
}

/// Records actions with the virtual time they left.
#[derive(Clone, Default)]
pub struct SimActuator {
    pub now: Arc<Mutex<u64>>,
    pub log: Arc<Mutex<Vec<(u64, Act)>>>,
}

impl Actuator for SimActuator {
    fn act(&mut self, _scope: &Scope, a: &Act) -> Result<(), ActError> {
        let t = *self.now.lock().unwrap_or_else(|p| p.into_inner());
        self.log.lock().unwrap_or_else(|p| p.into_inner()).push((t, a.clone()));
        Ok(())
    }
}

pub fn scope() -> Scope {
    Scope::window(1, "w1", Frame::default())
}

/// Runs one program against one world.
pub fn run(world: &mut dyn World, program: &str, cfg: &SimConfig) -> SimRun {
    let mut core = Core::new(Limits {
        tick_hz: cfg.tick_hz,
        ..cfg.limits.clone()
    });
    let frame = world.frame_us().max(1);
    let delay = cfg.sensor_delay_us.unwrap_or(world.sensor_delay_us());
    let act = SimActuator::default();
    let mut actuator = act.clone();
    let mut sensors = SceneSensors::new(Arc::new(world.scene(0)));
    let armed = core.arm(program, scope(), 0, &mut sensors).map(|a| a.line);
    let mut out = SimRun {
        armed: armed.clone(),
        ok: false,
        detail: String::new(),
        latencies_us: Vec::new(),
        missed: 0,
        actions: Vec::new(),
        summary: None,
        eval_ns: Vec::new(),
    };
    if armed.is_err() {
        out.detail = "not armed".into();
        return out;
    }
    let period = 1_000_000 / cfg.tick_hz.max(1) as u64;
    let (mut t, mut next_frame, mut next_tick) = (0u64, frame, period);
    let mut scenes: std::collections::VecDeque<(u64, Arc<Scene>)> = Default::default();
    let mut inflight: std::collections::VecDeque<(u64, Act)> = Default::default();
    let mut ends: Vec<u64> = Vec::new();
    let mut taken = 0usize;
    let mut current = sensors.scene.clone();
    while t <= cfg.duration_us {
        world.step(t);
        while inflight.front().is_some_and(|(at, _)| *at <= t) {
            if let Some((_, a)) = inflight.pop_front() {
                world.apply(t, &a);
            }
        }
        if t >= next_frame {
            scenes.push_back((t + delay, Arc::new(world.scene(t))));
            next_frame += frame;
        }
        let mut eval = false;
        while scenes.front().is_some_and(|(at, _)| *at <= t) {
            if let Some((_, s)) = scenes.pop_front() {
                if cfg.event_wake && !s.same_content(&current) {
                    eval = true;
                }
                current = s.clone();
                sensors.set(s);
            }
        }
        if t >= next_tick {
            eval = true;
            next_tick += period;
        }
        if eval && core.running() > 0 {
            *act.now.lock().unwrap_or_else(|p| p.into_inner()) = t + cfg.inject_us;
            let t0 = std::time::Instant::now();
            let ended = core.tick(t, &mut sensors, &mut actuator);
            out.eval_ns.push(t0.elapsed().as_nanos() as u64);
            let log = act.log.lock().unwrap_or_else(|p| p.into_inner());
            for (at, a) in log[taken..].iter() {
                inflight.push_back((*at + cfg.extra_delay_us, a.clone()));
            }
            taken = log.len();
            drop(log);
            for s in ended {
                ends.push(t + cfg.inject_us);
                out.summary = Some(s);
            }
        }
        if core.running() == 0 || world.finished() {
            // Let what was sent land.
            for (_, a) in inflight.drain(..) {
                world.apply(t, &a);
            }
            break;
        }
        t += cfg.step_us;
    }
    if core.running() > 0 {
        let ended = core.cancel(&crate::runtime::Select::All, "the simulation ended", t, &mut actuator);
        out.summary = ended.into_iter().next();
    }
    out.actions = act.log.lock().unwrap_or_else(|p| p.into_inner()).clone();
    // Latency: for each trigger, the first action or end at or after it, before the next trigger.
    let mut responses: Vec<u64> = out
        .actions
        .iter()
        .filter(|(_, a)| !matches!(a, Act::Up(_)) || world.release_answers())
        .map(|(t, _)| *t + cfg.extra_delay_us)
        .chain(ends.iter().copied())
        .collect();
    responses.sort_unstable();
    let trig = world.triggers();
    for (k, tr) in trig.iter().enumerate() {
        let until = trig.get(k + 1).copied().unwrap_or(u64::MAX);
        match responses.iter().find(|r| **r >= *tr && **r < until) {
            Some(r) => out.latencies_us.push(r - tr),
            None => out.missed += 1,
        }
    }
    let (ok, detail) = world.outcome();
    out.ok = ok;
    out.detail = detail;
    out
}

fn clock(t: u64) -> (u32, u32, u32) {
    let s = 12 * 3600 + (t / S) as u32;
    (s / 3600 % 24, s / 60 % 60, s % 60)
}

fn base(t: u64, title: &str) -> Scene {
    Scene {
        caps: Caps::ALL,
        frame_us: t,
        windows: vec![Window {
            key: 1,
            pid: 10,
            title: title.into(),
            rect: Rect::new(0, 0, 1000, 600),
            own: false,
            front: true,
        }],
        clock: clock(t),
        ..Scene::default()
    }
}

fn graphemes(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    skyclimb_input::text::clusters(s)
        .into_iter()
        .map(|r| chars[r].iter().collect())
        .collect()
}

/// A text field the world edits and the program types into (caret, selection, keys).
#[derive(Clone, Debug)]
pub struct Field {
    pub text: Vec<String>,
    pub caret: usize,
    pub sel: usize,
    skip_delete: bool,
    pub refused: usize,
}

impl Field {
    pub fn new(s: &str) -> Field {
        let text = graphemes(s);
        Field {
            caret: text.len(),
            text,
            sel: 0,
            skip_delete: false,
            refused: 0,
        }
    }

    pub fn value(&self) -> String {
        self.text.concat()
    }

    /// Applies a key or text action. Returns removed graphemes.
    pub fn apply(&mut self, a: &Act) -> Vec<String> {
        match a {
            Act::Caret { index, select, expect, .. } => {
                let got: String = self.text.iter().skip(*index).take(*select).cloned().collect();
                if expect.as_ref().is_some_and(|e| *e != got) {
                    // The engine re-reads the field and refuses; the delete that follows is not sent.
                    self.refused += 1;
                    self.skip_delete = true;
                    self.sel = 0;
                } else {
                    self.caret = (*index).min(self.text.len());
                    self.sel = (*select).min(self.text.len() - self.caret);
                }
                Vec::new()
            }
            Act::Press { chord, .. } => match chord.as_str() {
                "delete" | "backspace" => {
                    if std::mem::take(&mut self.skip_delete) {
                        return Vec::new();
                    }
                    let n = if self.sel > 0 { self.sel } else { 1 };
                    let start = if self.sel == 0 && chord == "backspace" {
                        self.caret.saturating_sub(1)
                    } else {
                        self.caret
                    };
                    let end = (start + n).min(self.text.len());
                    self.sel = 0;
                    self.caret = start;
                    self.text.drain(start..end).collect()
                }
                "ctrl+end" | "end" => {
                    self.caret = self.text.len();
                    self.sel = 0;
                    Vec::new()
                }
                "ctrl+home" | "home" => {
                    self.caret = 0;
                    self.sel = 0;
                    Vec::new()
                }
                _ => Vec::new(),
            },
            Act::Type { text, .. } => {
                let end = (self.caret + self.sel).min(self.text.len());
                let removed: Vec<String> = self.text.drain(self.caret..end).collect();
                let add = graphemes(text);
                let n = add.len();
                for (k, g) in add.into_iter().enumerate() {
                    self.text.insert(self.caret + k, g);
                }
                self.caret += n;
                self.sel = 0;
                removed
            }
            _ => Vec::new(),
        }
    }
}

fn field_element(f: &Field) -> Element {
    Element {
        win: 1,
        r: 5,
        role: "edit".into(),
        name: "Password".into(),
        value: Some(f.value()),
        rect: Rect::new(100, 100, 600, 30),
        enabled: true,
        focused: true,
        checked: false,
        password: false,
    }
}

// ------------------------------------------------------------------------------------------------
// The Password Game's fire

/// Fire starts in a random character every few seconds; each fire lights its neighbours 700 ms
/// after it caught. Fire reaching the egg loses the game.
pub struct FireWorld {
    pub field: Field,
    rng: Rng,
    next_ignite: u64,
    /// Each burning grapheme's ignition time, by position (kept in step with the text).
    lit: Vec<Option<u64>>,
    spread_us: u64,
    pub triggers: Vec<u64>,
    pub ignitions: usize,
    pub lost: usize,
    pub max_burning: usize,
    pub egg_burned: bool,
    pub deleted: usize,
}

const FIRE: &str = "🔥";
const EGG: &str = "🥚";

impl FireWorld {
    pub fn new(seed: u64) -> FireWorld {
        let field = Field::new("paul🥚is9safe25XXXIIIhello🏋️‍♂️strongMgFe12:45🌕");
        let n = field.text.len();
        FireWorld {
            field,
            rng: Rng::new(seed),
            next_ignite: 2 * S,
            lit: vec![None; n],
            spread_us: 700 * MS,
            triggers: Vec::new(),
            ignitions: 0,
            lost: 0,
            max_burning: 0,
            egg_burned: false,
            deleted: 0,
        }
    }

    fn sync(&mut self) {
        // Keep `lit` aligned with the text after edits: fire marks follow the fire graphemes.
        let mut lit = Vec::with_capacity(self.field.text.len());
        let mut old = self.lit.iter().copied().filter(|x| x.is_some());
        for g in &self.field.text {
            lit.push(if g == FIRE { old.next().flatten() } else { None });
        }
        self.lit = lit;
    }
}

impl World for FireWorld {
    fn step(&mut self, t: u64) {
        if t >= self.next_ignite {
            let cands: Vec<usize> = (0..self.field.text.len())
                .filter(|&i| self.field.text[i] != FIRE && self.field.text[i] != EGG)
                .collect();
            if !cands.is_empty() {
                let i = cands[self.rng.below(cands.len())];
                self.field.text[i] = FIRE.into();
                self.lit[i] = Some(t);
                self.triggers.push(t);
                self.ignitions += 1;
                self.lost += 1;
            }
            self.next_ignite = t + (self.rng.range(3.0, 6.0) * S as f64) as u64;
        }
        let n = self.field.text.len();
        let due: Vec<usize> = (0..n).filter(|&i| self.lit[i].is_some_and(|at| t >= at + self.spread_us)).collect();
        for i in due {
            self.lit[i] = Some(t);
            for j in [i.wrapping_sub(1), i + 1] {
                if j < n && self.field.text[j] != FIRE {
                    if self.field.text[j] == EGG {
                        self.egg_burned = true;
                    }
                    self.field.text[j] = FIRE.into();
                    self.lit[j] = Some(t);
                    self.lost += 1;
                }
            }
        }
        let burning = self.field.text.iter().filter(|g| *g == FIRE).count();
        self.max_burning = self.max_burning.max(burning);
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "The Password Game");
        s.elements.push(field_element(&self.field));
        s
    }

    fn apply(&mut self, _t: u64, a: &Act) {
        let removed = self.field.apply(a);
        self.deleted += removed.iter().filter(|g| *g == FIRE).count();
        if removed.iter().any(|g| g == EGG) {
            self.egg_burned = true;
        }
        self.sync();
    }

    fn triggers(&self) -> Vec<u64> {
        self.triggers.clone()
    }

    fn outcome(&self) -> (bool, String) {
        let egg = self.field.text.iter().any(|g| g == EGG) && !self.egg_burned;
        (
            egg,
            format!(
                "{} fires started, {} characters lost to fire, at most {} burning at once, {} put out, egg {}, {} stale deletes refused",
                self.ignitions,
                self.lost,
                self.max_burning,
                self.deleted,
                if egg { "safe" } else { "lost" },
                self.field.refused
            ),
        )
    }

    fn frame_us(&self) -> u64 {
        MS
    }

    fn sensor_delay_us(&self) -> u64 {
        10 * MS
    }
}

// ------------------------------------------------------------------------------------------------
// Feeding the caterpillar

/// The caterpillar starves when nothing new to eat appears for 60 s.
pub struct FeedWorld {
    pub field: Field,
    last_fed: u64,
    pub feeds: usize,
    pub max_gap: u64,
    pub starved: bool,
    /// Scripted user typing (start, end): the program must pause and resume.
    pub user: Option<(u64, u64)>,
    now: u64,
}

impl FeedWorld {
    pub fn new(user: Option<(u64, u64)>) -> FeedWorld {
        FeedWorld {
            field: Field::new("paul🥚🐛"),
            last_fed: 0,
            feeds: 0,
            max_gap: 0,
            starved: false,
            user,
            now: 0,
        }
    }
}

impl World for FeedWorld {
    fn step(&mut self, t: u64) {
        self.now = t;
        if t > self.last_fed + 60 * S {
            self.starved = true;
        }
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "The Password Game");
        s.elements.push(field_element(&self.field));
        if let Some((a, b)) = self.user
            && t >= a
        {
            s.user_input_us = Some(t.min(b));
        }
        s
    }

    fn apply(&mut self, t: u64, a: &Act) {
        if let Act::Type { text, .. } = a
            && text.contains("🐛")
        {
            self.max_gap = self.max_gap.max(t - self.last_fed);
            self.last_fed = t;
            self.feeds += 1;
        }
        self.field.apply(a);
    }

    fn triggers(&self) -> Vec<u64> {
        Vec::new()
    }

    fn outcome(&self) -> (bool, String) {
        let gap = self.max_gap.max(self.now.saturating_sub(self.last_fed));
        (
            !self.starved,
            format!(
                "{} feeds, longest gap {:.1} s, caterpillar {}, field ends \"{}\"",
                self.feeds,
                gap as f64 / S as f64,
                if self.starved { "starved" } else { "fed" },
                crate::value::clip(&self.field.value(), 24)
            ),
        )
    }

    fn frame_us(&self) -> u64 {
        MS
    }

    fn sensor_delay_us(&self) -> u64 {
        10 * MS
    }
}

// ------------------------------------------------------------------------------------------------
// A Chrome-dinosaur-style runner

#[derive(Clone, Debug)]
struct Obstacle {
    x: f64,
    w: f64,
    h: f64,
    cleared: bool,
    trig: bool,
}

/// Speed grows from 450 to 900 px/s. A jump lasts 600 ms and peaks at 110 px; Space only works
/// on the ground. The player is at x 100 to 140, the ground at y 300.
pub struct DinoWorld {
    rng: Rng,
    t: u64,
    v: f64,
    obs: Vec<Obstacle>,
    jump_at: Option<u64>,
    next_gap: f64,
    pub crashed: Option<u64>,
    pub cleared: usize,
    pub jumps: usize,
    pub triggers: Vec<u64>,
    /// The rule's trigger distance: base + k * speed (px ahead of the player's front).
    pub lead: (f64, f64),
}

const JUMP_US: u64 = 600 * MS;
const JUMP_H: f64 = 110.0;
const PLAYER: (f64, f64) = (100.0, 140.0);
const GROUND: i32 = 300;
pub const DINO_GREY: u32 = 0x535353;

impl DinoWorld {
    pub fn new(seed: u64, lead: (f64, f64)) -> DinoWorld {
        DinoWorld {
            rng: Rng::new(seed),
            t: 0,
            v: 450.0,
            obs: Vec::new(),
            jump_at: None,
            next_gap: 400.0,
            crashed: None,
            cleared: 0,
            jumps: 0,
            triggers: Vec::new(),
            lead,
        }
    }

    fn height(&self, t: u64) -> f64 {
        match self.jump_at {
            Some(a) if t < a + JUMP_US => {
                let x = (t - a) as f64 / JUMP_US as f64;
                4.0 * JUMP_H * x * (1.0 - x)
            }
            _ => 0.0,
        }
    }
}

impl World for DinoWorld {
    fn step(&mut self, t: u64) {
        if self.crashed.is_some() {
            return;
        }
        let dt = (t - self.t) as f64 / S as f64;
        self.t = t;
        self.v = (450.0 + 10.0 * t as f64 / S as f64).min(900.0);
        if self.jump_at.is_some_and(|a| t >= a + JUMP_US) {
            self.jump_at = None;
        }
        let h = self.height(t);
        let lead = self.lead.0 + self.lead.1 * self.v;
        for o in &mut self.obs {
            o.x -= self.v * dt;
            if !o.trig && o.x - PLAYER.1 < lead {
                o.trig = true;
                self.triggers.push(t);
            }
            let overlap = o.x < PLAYER.1 && o.x + o.w > PLAYER.0;
            if overlap && h < o.h {
                self.crashed = Some(t);
            }
            if !o.cleared && o.x + o.w < PLAYER.0 {
                o.cleared = true;
                self.cleared += 1;
            }
        }
        self.obs.retain(|o| o.x + o.w > -20.0);
        let last_x = self.obs.last().map(|o| o.x + o.w).unwrap_or(0.0);
        if 1000.0 - last_x > self.next_gap {
            let (w, hh) = (self.rng.range(17.0, 50.0), self.rng.range(35.0, 50.0));
            self.obs.push(Obstacle {
                x: 1000.0,
                w,
                h: hh,
                cleared: false,
                trig: false,
            });
            self.next_gap = self.rng.range(380.0, 800.0) + 0.35 * self.v;
        }
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "chrome://dino");
        let h = self.height(t);
        s.sprites.push(Sprite {
            color: DINO_GREY,
            rect: Rect::new(PLAYER.0 as i32, GROUND - 43 - h as i32, 40, 43),
            vel: (0.0, 0.0),
        });
        // The ground line.
        s.sprites.push(Sprite {
            color: DINO_GREY,
            rect: Rect::new(0, GROUND, 1000, 2),
            vel: (0.0, 0.0),
        });
        for o in &self.obs {
            s.sprites.push(Sprite {
                color: DINO_GREY,
                rect: Rect::new(o.x.round() as i32, GROUND - o.h as i32, o.w as i32, o.h as i32),
                vel: (0.0, 0.0),
            });
        }
        s
    }

    fn apply(&mut self, t: u64, a: &Act) {
        if let Act::Press { chord, .. } = a
            && (chord == "space" || chord == "up")
            && self.jump_at.is_none()
            && self.crashed.is_none()
        {
            self.jump_at = Some(t);
            self.jumps += 1;
        }
    }

    fn triggers(&self) -> Vec<u64> {
        self.triggers.clone()
    }

    fn outcome(&self) -> (bool, String) {
        (
            self.crashed.is_none(),
            match self.crashed {
                Some(c) => format!(
                    "crashed at {:.1} s (speed {:.0} px/s) after {} obstacles, {} jumps",
                    c as f64 / S as f64,
                    self.v,
                    self.cleared,
                    self.jumps
                ),
                None => format!(
                    "{} obstacles cleared, {} jumps, top speed {:.0} px/s",
                    self.cleared, self.jumps, self.v
                ),
            },
        )
    }

    fn finished(&self) -> bool {
        self.crashed.is_some()
    }
}

// ------------------------------------------------------------------------------------------------
// A button that becomes enabled

pub struct ButtonWorld {
    at: u64,
    pub clicked: Option<u64>,
    pub early: bool,
    rect: Rect,
}

impl ButtonWorld {
    pub fn new(seed: u64) -> ButtonWorld {
        let mut r = Rng::new(seed);
        ButtonWorld {
            at: (r.range(1.0, 6.0) * S as f64) as u64,
            clicked: None,
            early: false,
            rect: Rect::new(400, 400, 120, 40),
        }
    }
}

impl World for ButtonWorld {
    fn step(&mut self, _t: u64) {}

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "Checkout");
        s.elements.push(Element {
            win: 1,
            r: 8,
            role: "button".into(),
            name: "Continue later".into(),
            rect: Rect::new(100, 400, 150, 40),
            enabled: true,
            ..Element::default()
        });
        s.elements.push(Element {
            win: 1,
            r: 9,
            role: "button".into(),
            name: "Continue".into(),
            rect: self.rect,
            enabled: t >= self.at && self.clicked.is_none(),
            ..Element::default()
        });
        s
    }

    fn apply(&mut self, t: u64, a: &Act) {
        if let Act::Click { at, .. } = a
            && self.rect.contains(at.0, at.1)
        {
            if t < self.at {
                self.early = true;
            } else if self.clicked.is_none() {
                self.clicked = Some(t);
            }
        }
    }

    fn triggers(&self) -> Vec<u64> {
        vec![self.at]
    }

    fn outcome(&self) -> (bool, String) {
        match self.clicked {
            Some(c) if !self.early => (true, format!("clicked {:.0} ms after it was enabled", (c - self.at) as f64 / 1e3)),
            _ => (false, format!("clicked: {:?}, early: {}", self.clicked, self.early)),
        }
    }

    fn frame_us(&self) -> u64 {
        MS
    }

    fn sensor_delay_us(&self) -> u64 {
        10 * MS
    }
}

// ------------------------------------------------------------------------------------------------
// A dialog that keeps coming back

pub struct DialogWorld {
    rng: Rng,
    shown: Option<u64>,
    next: u64,
    pub triggers: Vec<u64>,
    pub dismissed: Vec<u64>,
}

impl DialogWorld {
    pub fn new(seed: u64) -> DialogWorld {
        DialogWorld {
            rng: Rng::new(seed),
            shown: None,
            next: 2 * S,
            triggers: Vec::new(),
            dismissed: Vec::new(),
        }
    }
}

impl World for DialogWorld {
    fn step(&mut self, t: u64) {
        if self.shown.is_none() && t >= self.next {
            self.shown = Some(t);
            self.triggers.push(t);
        }
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "Bank - Accounts");
        if self.shown.is_some() {
            s.windows[0].front = false;
            s.windows.push(Window {
                key: 2,
                pid: 10,
                title: "Session expiring".into(),
                rect: Rect::new(300, 200, 400, 200),
                own: false,
                front: true,
            });
        }
        s
    }

    fn apply(&mut self, t: u64, a: &Act) {
        if let (Some(at), Act::Press { chord, .. }) = (self.shown, a)
            && chord == "escape"
        {
            self.dismissed.push(t - at);
            self.shown = None;
            self.next = t + (self.rng.range(3.0, 8.0) * S as f64) as u64;
        }
    }

    fn triggers(&self) -> Vec<u64> {
        self.triggers.clone()
    }

    fn outcome(&self) -> (bool, String) {
        let ok = self.shown.is_none() && self.dismissed.len() == self.triggers.len() && self.dismissed.iter().all(|d| *d < S);
        (ok, format!("{} dialogs, {} dismissed", self.triggers.len(), self.dismissed.len()))
    }

    fn frame_us(&self) -> u64 {
        MS
    }

    fn sensor_delay_us(&self) -> u64 {
        10 * MS
    }
}

// ------------------------------------------------------------------------------------------------
// Keep the pointer on a moving target

pub struct FollowWorld {
    pointer: (i32, i32),
    t: u64,
    sum: f64,
    n: u64,
    inside: u64,
}

impl FollowWorld {
    pub fn new() -> FollowWorld {
        FollowWorld {
            pointer: (10, 10),
            t: 0,
            sum: 0.0,
            n: 0,
            inside: 0,
        }
    }

    fn target(t: u64) -> (f64, f64) {
        let s = t as f64 / S as f64;
        let tau = std::f64::consts::TAU;
        (500.0 + 300.0 * (tau * 0.2 * s).sin(), 300.0 + 180.0 * (tau * 0.31 * s + 1.0).sin())
    }
}

impl Default for FollowWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl World for FollowWorld {
    fn step(&mut self, t: u64) {
        self.t = t;
        // Score after the first second (the program needs a frame to find it).
        if t > S && t.is_multiple_of(MS) {
            let (x, y) = Self::target(t);
            let d = ((x - self.pointer.0 as f64).powi(2) + (y - self.pointer.1 as f64).powi(2)).sqrt();
            self.sum += d;
            self.n += 1;
            if d <= 15.0 {
                self.inside += 1;
            }
        }
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "Aim trainer");
        let (x, y) = Self::target(t);
        s.sprites.push(Sprite {
            color: 0xE53935,
            rect: Rect::new(x.round() as i32 - 15, y.round() as i32 - 15, 30, 30),
            vel: (0.0, 0.0),
        });
        s.pointer = Some(self.pointer);
        s
    }

    fn apply(&mut self, _t: u64, a: &Act) {
        if let Act::Move { at } = a {
            self.pointer = *at;
        }
    }

    fn triggers(&self) -> Vec<u64> {
        Vec::new()
    }

    fn outcome(&self) -> (bool, String) {
        let mean = self.sum / self.n.max(1) as f64;
        let share = self.inside as f64 / self.n.max(1) as f64;
        (
            share > 0.9,
            format!(
                "pointer {:.1} px from the target centre on average, inside it {:.0}% of the time",
                mean,
                share * 100.0
            ),
        )
    }
}

// ------------------------------------------------------------------------------------------------
// Hold the right arrow until the car is parked

pub struct CarWorld {
    t: u64,
    pub x: f64,
    v: f64,
    right: bool,
    pub triggers: Vec<u64>,
    target: f64,
}

impl CarWorld {
    pub fn new(target: f64) -> CarWorld {
        CarWorld {
            t: 0,
            x: 100.0,
            v: 0.0,
            right: false,
            triggers: Vec::new(),
            target,
        }
    }
}

impl World for CarWorld {
    fn step(&mut self, t: u64) {
        let dt = (t - self.t) as f64 / S as f64;
        self.t = t;
        if self.right {
            self.v = (self.v + 600.0 * dt).min(500.0);
        } else {
            self.v = (self.v - 800.0 * dt).max(0.0);
        }
        self.x += self.v * dt;
        if self.triggers.is_empty() && self.x + self.v * self.v / 1600.0 >= self.target - 12.0 {
            self.triggers.push(t);
        }
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "Parking level");
        s.sprites.push(Sprite {
            color: 0x1E88E5,
            rect: Rect::new(self.x.round() as i32 - 30, 220, 60, 30),
            vel: (0.0, 0.0),
        });
        s
    }

    fn apply(&mut self, _t: u64, a: &Act) {
        match a {
            Act::Down(c) if c == "right" => self.right = true,
            Act::Up(c) if c == "right" => self.right = false,
            _ => {}
        }
    }

    fn triggers(&self) -> Vec<u64> {
        self.triggers.clone()
    }

    fn outcome(&self) -> (bool, String) {
        let err = self.x - self.target;
        (
            err.abs() <= 15.0 && self.v < 1.0 && !self.right,
            format!("stopped at x {:.1} (target {:.0}, off by {:+.1} px)", self.x, self.target, err),
        )
    }

    fn release_answers(&self) -> bool {
        true
    }
}

// ------------------------------------------------------------------------------------------------
// Whack-a-mole

pub struct MoleWorld {
    rng: Rng,
    mole: Option<(Rect, u64)>,
    next: u64,
    pub triggers: Vec<u64>,
    pub hits: usize,
    pub misses: usize,
    pub stray: usize,
}

impl MoleWorld {
    pub fn new(seed: u64) -> MoleWorld {
        MoleWorld {
            rng: Rng::new(seed),
            mole: None,
            next: S,
            triggers: Vec::new(),
            hits: 0,
            misses: 0,
            stray: 0,
        }
    }
}

impl World for MoleWorld {
    fn step(&mut self, t: u64) {
        if let Some((_, at)) = self.mole
            && t >= at + 900 * MS
        {
            self.mole = None;
            self.misses += 1;
            self.next = t + (self.rng.range(0.3, 0.7) * S as f64) as u64;
        }
        if self.mole.is_none() && t >= self.next {
            let k = self.rng.below(6);
            let r = Rect::new(150 + (k % 3) as i32 * 200, 200 + (k / 3) as i32 * 180, 40, 40);
            self.mole = Some((r, t));
            self.triggers.push(t);
        }
    }

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "Whack");
        for k in 0..6 {
            s.sprites.push(Sprite {
                color: 0x3E2723,
                rect: Rect::new(140 + (k % 3) * 200, 235 + (k / 3) * 180, 60, 12),
                vel: (0.0, 0.0),
            });
        }
        if let Some((r, _)) = self.mole {
            s.sprites.push(Sprite {
                color: 0x8D6E63,
                rect: r,
                vel: (0.0, 0.0),
            });
        }
        s
    }

    fn apply(&mut self, t: u64, a: &Act) {
        if let Act::Click { at, .. } = a {
            match self.mole {
                Some((r, _)) if r.contains(at.0, at.1) => {
                    self.hits += 1;
                    self.mole = None;
                    self.next = t + (self.rng.range(0.3, 0.7) * S as f64) as u64;
                }
                _ => self.stray += 1,
            }
        }
    }

    fn triggers(&self) -> Vec<u64> {
        self.triggers.clone()
    }

    fn outcome(&self) -> (bool, String) {
        (
            self.misses == 0 && self.hits > 0,
            format!("{} hit, {} got away, {} stray clicks", self.hits, self.misses, self.stray),
        )
    }
}

// ------------------------------------------------------------------------------------------------
// A reaction level: click when the box turns green

pub struct ReactionWorld {
    at: u64,
    pub clicked: Option<u64>,
    pub early: bool,
}

impl ReactionWorld {
    pub fn new(seed: u64) -> ReactionWorld {
        let mut r = Rng::new(seed);
        ReactionWorld {
            at: (r.range(2.0, 5.0) * S as f64) as u64,
            clicked: None,
            early: false,
        }
    }
}

impl World for ReactionWorld {
    fn step(&mut self, _t: u64) {}

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "Reaction test");
        s.sprites.push(Sprite {
            color: if t >= self.at { 0x4CAF50 } else { 0xF44336 },
            rect: Rect::new(300, 200, 300, 200),
            vel: (0.0, 0.0),
        });
        s
    }

    fn apply(&mut self, t: u64, a: &Act) {
        if let Act::Click { .. } = a {
            if t < self.at {
                self.early = true;
            } else if self.clicked.is_none() {
                self.clicked = Some(t);
            }
        }
    }

    fn triggers(&self) -> Vec<u64> {
        vec![self.at]
    }

    fn outcome(&self) -> (bool, String) {
        match self.clicked {
            Some(c) if !self.early => (
                true,
                format!("reaction {:.1} ms (a person: about 273 ms)", (c - self.at) as f64 / 1e3),
            ),
            _ => (false, format!("clicked {:?}, early {}", self.clicked, self.early)),
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Text that appears (OCR) wakes the model

pub struct TextWorld {
    at: u64,
}

impl TextWorld {
    pub fn new(seed: u64) -> TextWorld {
        let mut r = Rng::new(seed);
        TextWorld {
            at: (r.range(2.0, 8.0) * S as f64) as u64,
        }
    }
}

impl World for TextWorld {
    fn step(&mut self, _t: u64) {}

    fn scene(&self, t: u64) -> Scene {
        let mut s = base(t, "I'm not a robot");
        s.texts.push((
            Rect::new(420, 85, 200, 30),
            if t >= self.at { "Level 16" } else { "Level 15" }.into(),
        ));
        s.texts.push((Rect::new(420, 300, 200, 30), "Click every bus".into()));
        s
    }

    fn apply(&mut self, _t: u64, _a: &Act) {}

    fn triggers(&self) -> Vec<u64> {
        vec![self.at]
    }

    fn outcome(&self) -> (bool, String) {
        (true, "text level watched".into())
    }

    fn sensor_delay_us(&self) -> u64 {
        // Capture plus Windows OCR of a small band (1 to 4 ms measured).
        5 * MS
    }
}

// ------------------------------------------------------------------------------------------------
// Statistics

pub fn percentile(v: &[u64], p: f64) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let k = ((s.len() - 1) as f64 * p).round() as usize;
    Some(s[k])
}

pub fn ms(us: Option<u64>) -> String {
    match us {
        Some(u) => format!("{:.1}", u as f64 / 1e3),
        None => "-".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_caret_delete_and_type() {
        let mut f = Field::new("ab🔥c🥚");
        f.apply(&Act::Caret {
            field: crate::act::FieldTarget {
                query: crate::lang::ElemRef::Ref(5),
                r: Some(5),
                rect: Rect::default(),
            },
            index: 2,
            select: 1,
            expect: Some("🔥".into()),
        });
        let gone = f.apply(&Act::Press {
            chord: "delete".into(),
            field: None,
        });
        assert_eq!(gone, vec!["🔥".to_string()]);
        assert_eq!(f.value(), "abc🥚");
        f.apply(&Act::Press {
            chord: "ctrl+end".into(),
            field: None,
        });
        f.apply(&Act::Type {
            text: "🐛".into(),
            field: None,
        });
        assert_eq!(f.value(), "abc🥚🐛");
    }

    #[test]
    fn rng_is_repeatable() {
        let (mut a, mut b) = (Rng::new(7), Rng::new(7));
        for _ in 0..10 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        assert!((0..1000).map(|_| a.f()).all(|x| (0.0..1.0).contains(&x)));
    }
}
