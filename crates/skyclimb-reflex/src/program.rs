//! One armed program: evaluation of its rules against sensors, firing, cooldowns, rate caps,
//! pauses, no-effect detection and its end. Deterministic: time comes in as microseconds.

use crate::act::{Act, ActError, Actuator, FieldTarget};
use crate::lang::{self, Action, BinOp, Builtin, ElemRef, ElemTarget, Expr, Field, Func, Part, Pick, Pos, Region, Sensor, Trigger};
use crate::sense::{Scope, ScopeState, Sensors};
use crate::value::{Rect, Thing, Value, clip, glob, num};
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

/// What the user's own input does to programs that inject into the window they use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserPolicy {
    /// Pause, resume after `quiet_ms` without user input (the default, also in bypass).
    Pause,
    /// End the program.
    Cancel,
}

/// Runtime limits and defaults. Every field is a setting (see INTEGRATION.md).
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    pub tick_hz: u32,
    pub max_tick_hz: u32,
    pub max_programs: usize,
    pub max_rules: usize,
    pub default_life_ms: u64,
    pub max_life_ms: u64,
    /// Actions per second per program.
    pub rate: u32,
    pub max_rate: u32,
    /// Quiet time after the user's own input before an injecting program resumes.
    pub quiet_ms: u64,
    pub on_user_input: UserPolicy,
    /// A `when` rule that fires this many times in a row while what it watches stays the same
    /// ends its program.
    pub no_effect: u32,
    /// Refused actions in a row that end a program.
    pub max_refusals: u32,
    pub max_src: usize,
    pub max_wait_ms: u64,
    /// Least time between fires of a `when` rule without `every`/`cooldown`.
    pub default_cooldown_ms: u64,
    pub max_type_chars: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            tick_hz: 60,
            max_tick_hz: 120,
            max_programs: 8,
            max_rules: 12,
            default_life_ms: 5 * 60_000,
            max_life_ms: 60 * 60_000,
            rate: 20,
            max_rate: 100,
            quiet_ms: 1500,
            on_user_input: UserPolicy::Pause,
            no_effect: 20,
            max_refusals: 5,
            max_src: 4000,
            max_wait_ms: 40_000,
            default_cooldown_ms: 150,
            max_type_chars: 200,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// All rules finished, or `stop`.
    Done(Option<String>),
    /// `wake "message"`: the model should look now.
    Woke(String),
    Timeout,
    Cancelled(String),
    /// The user's STOP.
    Stopped,
    Error(String),
}

impl End {
    pub fn word(&self) -> &'static str {
        match self {
            End::Done(_) => "done",
            End::Woke(_) => "woke",
            End::Timeout => "timeout",
            End::Cancelled(_) => "cancelled",
            End::Stopped => "stopped",
            End::Error(_) => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseWhy {
    User,
    NotFront,
}

/// A program body written in Rust instead of rules (a game player that reads whole frames). It
/// runs inside a [`Program`], so the program's limits hold for it: its life, the rate cap, the
/// pause while the window is not in front or the user uses it, STOP, the end report.
pub trait Native: Send {
    /// One evaluation. `held`: the keys this program holds down now (released on a pause).
    fn tick(&mut self, s: &mut dyn Sensors, scope: &Scope, held: &[String]) -> NativeOut;
    /// Lines for the end report's "Last:" part.
    fn values(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// A word for the status line (after "N fired").
    fn status(&self) -> String {
        String::new()
    }
}

/// What a native body wants done on this tick.
#[derive(Clone, Debug, Default)]
pub struct NativeOut {
    pub acts: Vec<Act>,
    pub notes: Vec<String>,
    /// End the program and tell the model this.
    pub wake: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct RuleState {
    fired: u32,
    last_fire_us: Option<u64>,
    prev: Option<bool>,
    /// Condition stayed true since the last fire.
    true_since_fire: bool,
    retired: Option<&'static str>,
    streak: u32,
    last_fp: u64,
    held: Vec<String>,
    next_timer_us: u64,
    refused_row: u32,
    capped: u32,
    last_move: Option<(i32, i32)>,
}

#[derive(Clone, Debug)]
enum Site {
    Empty,
    Blob { prev: Option<(Rect, u64)>, vel: (f64, f64) },
    Changed { prev: Option<Value>, tick: u64, result: bool },
}

#[derive(Clone, Debug)]
struct Pending {
    due_us: u64,
    rule: usize,
    rest: Vec<Action>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub ticks: u64,
    pub actions: u64,
    pub capped: u64,
    pub refused: u64,
    pub paused_user_us: u64,
    pub paused_front_us: u64,
}

/// Everything a finished program tells the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub id: u32,
    pub name: String,
    pub scope: String,
    pub end: End,
    pub ran_us: u64,
    /// Per rule: its text (clipped), times fired, time from its last fire to the end, and why it retired.
    pub rules: Vec<(String, u32, Option<u64>, Option<&'static str>)>,
    pub values: Vec<(String, String)>,
    pub stats: Stats,
    pub notes: Vec<String>,
}

fn secs(us: u64) -> String {
    format!("{:.1} s", us as f64 / 1e6)
}

impl Summary {
    /// One compact paragraph for the model.
    pub fn line(&self) -> String {
        let mut s = format!("r{} \"{}\" on {} ended: ", self.id, self.name, self.scope);
        match &self.end {
            End::Done(None) => s.push_str("done"),
            End::Done(Some(m)) => s.push_str(&format!("done: {m}")),
            End::Woke(m) => s.push_str(&format!("woke: {m}")),
            End::Timeout => s.push_str("time limit reached"),
            End::Cancelled(w) => s.push_str(&format!("cancelled ({w})")),
            End::Stopped => s.push_str("STOPPED by the user"),
            End::Error(e) => s.push_str(&format!("error: {e}")),
        }
        s.push_str(&format!(" after {}.", secs(self.ran_us)));
        let parts: Vec<String> = self
            .rules
            .iter()
            .enumerate()
            .map(|(i, (_, n, last, ret))| {
                let mut p = format!(" rule {} fired {n}x", i + 1);
                if let Some(l) = last {
                    p.push_str(&format!(" (last {} before the end)", secs(*l)));
                }
                if let Some(r) = ret {
                    p.push_str(&format!(", finished by {r}"));
                }
                p
            })
            .collect();
        s.push_str(&parts.join(";"));
        s.push('.');
        let st = &self.stats;
        s.push_str(&format!(" {} actions", st.actions));
        if st.capped > 0 {
            s.push_str(&format!(", {} held back by the rate cap", st.capped));
        }
        if st.refused > 0 {
            s.push_str(&format!(", {} refused", st.refused));
        }
        if st.paused_user_us + st.paused_front_us > 0 {
            s.push_str(&format!(
                ", paused {} (user input {}, window not in front {})",
                secs(st.paused_user_us + st.paused_front_us),
                secs(st.paused_user_us),
                secs(st.paused_front_us)
            ));
        }
        s.push('.');
        if !self.values.is_empty() {
            let v: Vec<String> = self.values.iter().map(|(k, v)| format!("{k}={v}")).collect();
            s.push_str(&format!(" Last: {}.", v.join(", ")));
        }
        for n in self.notes.iter().rev().take(3).rev() {
            s.push_str(&format!(" Note: {n}."));
        }
        s
    }
}

pub struct Program {
    pub id: u32,
    pub name: String,
    pub ast: lang::Program,
    pub scope: Scope,
    pub armed_us: u64,
    pub life_us: u64,
    pub rate: u32,
    pub tick_hz: u32,
    quiet_ms: u64,
    rules: Vec<RuleState>,
    env: Vec<Value>,
    env_tick: Vec<u64>,
    sites: Vec<Site>,
    memo: HashMap<String, Value>,
    diff_base: HashMap<Rect, Vec<u32>>,
    pending: Vec<Pending>,
    recent: VecDeque<u64>,
    pub stats: Stats,
    pub pause: Option<(PauseWhy, u64)>,
    notes: Vec<String>,
    pub end: Option<End>,
    pub ended_us: u64,
    needs_input: bool,
    /// Keys put down with `down`, released at the end.
    down: Vec<String>,
    tick_no: u64,
    /// Last values of let and var slots, for the report.
    shown: Vec<Option<Value>>,
    /// Time each fire's actions went out (for latency measurements).
    pub fire_log: Vec<(u64, usize)>,
    pub log_fires: bool,
    native: Option<Box<dyn Native>>,
}

/// Evaluation context for one tick of one program.
struct Ev<'a> {
    p: &'a mut Program,
    s: &'a mut dyn Sensors,
    now: u64,
    st: ScopeState,
    fp: DefaultHasher,
    /// Whether the fingerprint should include builtins that move with time.
    timed: bool,
}

type ER<T> = Result<T, String>;

impl Program {
    pub fn new(id: u32, ast: lang::Program, mut scope: Scope, now_us: u64, limits: &Limits) -> Result<Program, String> {
        let h = &ast.header;
        if ast.rules.len() > limits.max_rules {
            return Err(format!("{} rules; at most {} per program", ast.rules.len(), limits.max_rules));
        }
        let life_ms = h.life_ms.unwrap_or(limits.default_life_ms);
        if life_ms > limits.max_life_ms {
            return Err(format!(
                "for {}: at most {} min per program",
                secs(life_ms * 1000),
                limits.max_life_ms / 60_000
            ));
        }
        let rate = h.rate.unwrap_or(limits.rate);
        if rate > limits.max_rate {
            return Err(format!("rate {rate}: at most {} actions per second", limits.max_rate));
        }
        let tick_hz = h.tick_hz.unwrap_or(limits.tick_hz);
        if tick_hz > limits.max_tick_hz {
            return Err(format!("tick {tick_hz}: at most {} per second", limits.max_tick_hz));
        }
        if let Some(r) = h.region {
            scope.region = Some(scope.frame.rect_to_screen(r));
        }
        let name = h.name.clone().unwrap_or_else(|| format!("r{id}"));
        let quiet_ms = h.quiet_ms.unwrap_or(limits.quiet_ms);
        let needs_input = ast.rules.iter().any(|r| r.actions.iter().any(|a| a.injects()));
        let n = ast.slots.len();
        let rules = ast
            .rules
            .iter()
            .map(|r| {
                let first = match r.trigger {
                    Trigger::Every(d) if !r.now => d,
                    Trigger::After(d) => d,
                    _ => 0,
                };
                RuleState {
                    next_timer_us: now_us + (r.start_ms + first) * 1000,
                    ..RuleState::default()
                }
            })
            .collect();
        Ok(Program {
            id,
            name,
            sites: vec![Site::Empty; ast.sites],
            ast,
            scope,
            armed_us: now_us,
            life_us: life_ms * 1000,
            rate,
            tick_hz,
            quiet_ms,
            rules,
            env: vec![Value::None; n],
            env_tick: vec![u64::MAX; n],
            memo: HashMap::new(),
            diff_base: HashMap::new(),
            pending: Vec::new(),
            recent: VecDeque::new(),
            stats: Stats::default(),
            pause: None,
            notes: Vec::new(),
            end: None,
            ended_us: 0,
            needs_input,
            down: Vec::new(),
            tick_no: 0,
            shown: vec![None; n],
            fire_log: Vec::new(),
            log_fires: false,
            native: None,
        })
    }

    /// Makes `n` the program's body (the rules, if any, still run first). It sends input.
    pub fn set_native(&mut self, n: Box<dyn Native>) {
        self.native = Some(n);
        self.needs_input = true;
    }

    pub fn is_native(&self) -> bool {
        self.native.is_some()
    }

    /// Initial `var` values and arm-time checks (needs the sensors).
    pub fn start(&mut self, s: &mut dyn Sensors) -> Result<Vec<String>, String> {
        let st = s.scope(&self.scope);
        if !st.alive {
            return Err(format!("{} is gone", self.scope.label));
        }
        if st.own {
            return Err("that is one of skyclimb's own windows: programs never act there".into());
        }
        let mut warn = Vec::new();
        let now = self.armed_us;
        for k in 0..self.ast.slots.len() {
            if self.ast.slots[k].var {
                let e = self.ast.slots[k].expr.clone();
                let mut ev = Ev::new(self, s, now, st);
                let v = ev.eval(&e)?;
                self.env[k] = v;
            }
        }
        // Fields written into must not be password fields; refs that do not exist yet are fine
        // (they may appear) but worth a word.
        for r in self.ast.rules.clone() {
            for a in &r.actions {
                if let Some(f) = a.writes_field() {
                    match s.element(&self.scope, f) {
                        Some(t) if t.password => {
                            return Err(format!("{f} is a password field: programs never type there"));
                        }
                        None => warn.push(format!("{f} is not there now")),
                        _ => {}
                    }
                }
            }
        }
        Ok(warn)
    }

    pub fn needs_input(&self) -> bool {
        self.needs_input
    }

    fn finish(&mut self, end: End, now: u64, act: &mut dyn Actuator) {
        if self.end.is_some() {
            return;
        }
        self.release_all(act);
        self.pending.clear();
        self.end = Some(end);
        self.ended_us = now;
    }

    fn release_all(&mut self, act: &mut dyn Actuator) {
        let mut keys: Vec<String> = std::mem::take(&mut self.down);
        for r in &mut self.rules {
            keys.append(&mut r.held);
        }
        for k in keys {
            // Releasing is always allowed; a failure here leaves nothing more to do.
            let _ = act.act(&self.scope, &Act::Up(k));
        }
    }

    fn release_rule(&mut self, i: usize, act: &mut dyn Actuator) {
        for k in std::mem::take(&mut self.rules[i].held) {
            let _ = act.act(&self.scope, &Act::Up(k));
        }
    }

    /// Ends the program from outside (cancel, STOP).
    pub fn cancel(&mut self, end: End, now: u64, act: &mut dyn Actuator) {
        self.finish(end, now, act);
    }

    pub fn summary(&self) -> Summary {
        let ended = if self.end.is_some() { self.ended_us } else { self.armed_us };
        Summary {
            id: self.id,
            name: self.name.clone(),
            scope: self.scope.label.clone(),
            end: self.end.clone().unwrap_or(End::Done(None)),
            ran_us: ended.saturating_sub(self.armed_us),
            rules: self
                .ast
                .rules
                .iter()
                .zip(&self.rules)
                .map(|(r, s)| {
                    (
                        clip(&r.src, 60),
                        s.fired,
                        s.last_fire_us.map(|l| ended.saturating_sub(l)),
                        s.retired,
                    )
                })
                .collect(),
            values: self
                .ast
                .slots
                .iter()
                .zip(&self.shown)
                .filter_map(|(s, v)| v.as_ref().map(|v| (s.name.clone(), v.brief())))
                .chain(self.native.as_ref().map(|n| n.values()).unwrap_or_default())
                .collect(),
            stats: self.stats.clone(),
            notes: self.notes.clone(),
        }
    }

    /// Status line for the overlay.
    pub fn status(&self, now: u64) -> String {
        let fired: u32 = self.rules.iter().map(|r| r.fired).sum();
        let left = (self.armed_us + self.life_us).saturating_sub(now) / 1_000_000;
        let mut s = format!("r{} {}: {fired} fired, {}:{:02} left", self.id, self.name, left / 60, left % 60);
        if let Some(n) = &self.native {
            let w = n.status();
            if !w.is_empty() {
                s = format!("r{} {}: {w}, {}:{:02} left", self.id, self.name, left / 60, left % 60);
            }
        }
        match self.pause {
            Some((PauseWhy::User, _)) => s.push_str(", paused while you use it"),
            Some((PauseWhy::NotFront, _)) => s.push_str(&format!(", paused: {} not in front", self.scope.label)),
            None => {}
        }
        s
    }

    /// Takes notes written by `note` since the last call.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    fn pause_for(&mut self, why: PauseWhy, now: u64, act: &mut dyn Actuator) {
        match self.pause {
            Some((w, _)) if w == why => {}
            _ => {
                self.close_pause(now);
                self.pause = Some((why, now));
                // Nothing stays held while the user has the keyboard or the window is away.
                let held: Vec<(usize, Vec<String>)> = self
                    .rules
                    .iter_mut()
                    .enumerate()
                    .map(|(i, r)| (i, std::mem::take(&mut r.held)))
                    .collect();
                for (_, keys) in held {
                    for k in keys {
                        let _ = act.act(&self.scope, &Act::Up(k));
                    }
                }
                // A native body's keys too: it sees them gone in `held` when it runs again.
                if self.native.is_some() {
                    for k in std::mem::take(&mut self.down) {
                        let _ = act.act(&self.scope, &Act::Up(k));
                    }
                }
            }
        }
    }

    fn close_pause(&mut self, now: u64) {
        if let Some((w, since)) = self.pause.take() {
            let d = now.saturating_sub(since);
            match w {
                PauseWhy::User => self.stats.paused_user_us += d,
                PauseWhy::NotFront => self.stats.paused_front_us += d,
            }
        }
    }

    /// One evaluation. Returns true when the program ended in it.
    pub fn tick(&mut self, now: u64, s: &mut dyn Sensors, act: &mut dyn Actuator, limits: &Limits) -> bool {
        if self.end.is_some() {
            return true;
        }
        if now >= self.armed_us + self.life_us {
            self.close_pause(now);
            self.finish(End::Timeout, now, act);
            return true;
        }
        let st = s.scope(&self.scope);
        if !st.alive {
            self.finish(End::Cancelled(format!("{} closed", self.scope.label)), now, act);
            return true;
        }
        if st.own {
            self.finish(End::Error("the window became one of skyclimb's own".into()), now, act);
            return true;
        }
        if self.needs_input {
            if !st.front {
                self.pause_for(PauseWhy::NotFront, now, act);
                return false;
            }
            if let Some(ago) = s.user_input_ago_ms()
                && ago < self.quiet_ms
            {
                if limits.on_user_input == UserPolicy::Cancel {
                    self.close_pause(now);
                    self.finish(End::Cancelled("the user took over".into()), now, act);
                    return true;
                }
                self.pause_for(PauseWhy::User, now, act);
                return false;
            }
        }
        self.close_pause(now);
        self.stats.ticks += 1;
        self.tick_no += 1;
        self.memo.clear();
        match self.run(now, s, act, st, limits) {
            Ok(()) => {}
            Err(e) => self.finish(End::Error(e), now, act),
        }
        if self.end.is_none() && self.native.is_some() {
            self.run_native(now, s, act);
        }
        if self.end.is_none() && self.native.is_none() && self.pending.is_empty() && self.rules.iter().all(|r| r.retired.is_some()) {
            self.finish(End::Done(None), now, act);
        }
        // Keep the slots' last values for the report.
        for k in 0..self.ast.slots.len() {
            if self.env_tick[k] == self.tick_no || self.ast.slots[k].var {
                self.shown[k] = Some(self.env[k].clone());
            }
        }
        self.end.is_some()
    }

    fn run(&mut self, now: u64, s: &mut dyn Sensors, act: &mut dyn Actuator, st: ScopeState, limits: &Limits) -> ER<()> {
        // Sequences waiting after a `wait`.
        let mut due: Vec<Pending> = Vec::new();
        self.pending.retain(|p| {
            if p.due_us <= now {
                due.push(p.clone());
                false
            } else {
                true
            }
        });
        for p in due {
            self.fire(p.rule, &p.rest, false, now, s, act, st, limits)?;
            if self.end.is_some() {
                return Ok(());
            }
        }
        for i in 0..self.ast.rules.len() {
            if self.end.is_some() {
                return Ok(());
            }
            if self.rules[i].retired.is_some() {
                continue;
            }
            let rule = self.ast.rules[i].clone();
            let start = self.armed_us + rule.start_ms * 1000;
            if now < start {
                continue;
            }
            if let Some(f) = rule.for_ms
                && now >= start + f * 1000
            {
                self.retire(i, "its time limit", act);
                continue;
            }
            if let Some(u) = &rule.until {
                let v = Ev::new(self, s, now, st).eval(u)?;
                if v.truthy() {
                    self.retire(i, "until", act);
                    continue;
                }
            }
            match &rule.trigger {
                Trigger::Every(d) => {
                    if now >= self.rules[i].next_timer_us {
                        let next = self.rules[i].next_timer_us + d * 1000;
                        self.rules[i].next_timer_us = if next <= now { now + d * 1000 } else { next };
                        self.fire(i, &rule.actions, true, now, s, act, st, limits)?;
                    }
                }
                Trigger::After(_) => {
                    if now >= self.rules[i].next_timer_us {
                        self.fire(i, &rule.actions, true, now, s, act, st, limits)?;
                        self.retire(i, "after", act);
                    }
                }
                Trigger::When(c) | Trigger::On(c) => {
                    let mut ev = Ev::new(self, s, now, st);
                    let v = ev.eval(c)?;
                    let fp = ev.fp.finish();
                    let on = matches!(rule.trigger, Trigger::On(_));
                    let truthy = v.truthy();
                    if !truthy {
                        self.rules[i].prev = Some(false);
                        self.rules[i].true_since_fire = false;
                        self.rules[i].streak = 0;
                        if !self.rules[i].held.is_empty() {
                            self.release_rule(i, act);
                        }
                        continue;
                    }
                    if on && self.rules[i].prev == Some(true) {
                        continue;
                    }
                    let cd = rule.cooldown_ms.unwrap_or(if on || only_soft(&rule.actions) {
                        0
                    } else {
                        limits.default_cooldown_ms
                    });
                    if let Some(l) = self.rules[i].last_fire_us
                        && now < l + cd * 1000
                    {
                        continue;
                    }
                    let fired_before = self.rules[i].fired;
                    let went = self.fire(i, &rule.actions, true, now, s, act, st, limits)?;
                    if on && went {
                        self.rules[i].prev = Some(true);
                    }
                    if !on && went && self.rules[i].fired > fired_before {
                        let r = &mut self.rules[i];
                        if r.true_since_fire && fp == r.last_fp {
                            r.streak += 1;
                        } else {
                            r.streak = 0;
                        }
                        r.last_fp = fp;
                        r.true_since_fire = true;
                        if r.streak >= limits.no_effect {
                            return Err(format!(
                                "rule {} fired {} times in a row while what it watches stayed the same: its action has no effect there",
                                i + 1,
                                r.streak
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn run_native(&mut self, now: u64, s: &mut dyn Sensors, act: &mut dyn Actuator) {
        let Some(mut n) = self.native.take() else { return };
        let out = n.tick(s, &self.scope, &self.down);
        self.native = Some(n);
        for t in out.notes {
            if self.notes.len() < 20 {
                self.notes.push(clip(&t, 200));
            }
        }
        while self.recent.front().is_some_and(|t| *t + 1_000_000 <= now) {
            self.recent.pop_front();
        }
        for a in out.acts {
            // Releases always go out; anything else counts against the rate cap.
            let up = matches!(a, Act::Up(_));
            if !up && self.recent.len() >= self.rate as usize {
                self.stats.capped += 1;
                continue;
            }
            match act.act(&self.scope, &a) {
                Ok(()) => {
                    if !up {
                        self.recent.push_back(now);
                    }
                    self.stats.actions += 1;
                    match &a {
                        Act::Down(c) => {
                            if !self.down.contains(c) {
                                self.down.push(c.clone());
                            }
                        }
                        Act::Up(c) => self.down.retain(|d| d != c),
                        _ => {}
                    }
                }
                Err(ActError::Stopped) => {
                    self.finish(End::Stopped, now, act);
                    return;
                }
                Err(ActError::Busy(_)) => {
                    self.pause_for(PauseWhy::User, now, act);
                    return;
                }
                Err(ActError::Refused(m)) => {
                    // The first refusal's reason goes into the notes: a body that only ever gets
                    // refused otherwise looks like one that never acts.
                    if self.stats.refused == 0 && self.notes.len() < 20 {
                        self.notes.push(clip(&format!("{} refused: {m}", a.short()), 200));
                    }
                    self.stats.refused += 1;
                }
            }
        }
        if let Some(w) = out.wake {
            self.finish(End::Woke(w), now, act);
        }
    }

    fn retire(&mut self, i: usize, why: &'static str, act: &mut dyn Actuator) {
        self.rules[i].retired = Some(why);
        self.release_rule(i, act);
    }

    /// Runs a rule's actions. Returns whether the fire went out (false: held back by the cap).
    #[allow(clippy::too_many_arguments)]
    fn fire(
        &mut self,
        i: usize,
        actions: &[Action],
        counts: bool,
        now: u64,
        s: &mut dyn Sensors,
        act: &mut dyn Actuator,
        st: ScopeState,
        limits: &Limits,
    ) -> ER<bool> {
        // Resolve every action first (positions, text, indices) from this tick's sensing.
        let mut plan: Vec<Step> = Vec::new();
        for (k, a) in actions.iter().enumerate() {
            let mut ev = Ev::new(self, s, now, st);
            match ev.resolve(i, a)? {
                Step::Wait(d) => {
                    if k + 1 < actions.len() {
                        plan.push(Step::Later(d, actions[k + 1..].to_vec()));
                    }
                    break;
                }
                st2 => plan.push(st2),
            }
        }
        let sends: usize = plan.iter().map(|p| p.cost()).sum();
        if sends == 0 && plan.iter().all(|p| matches!(p, Step::Noop)) {
            return Ok(false);
        }
        while self.recent.front().is_some_and(|t| *t + 1_000_000 <= now) {
            self.recent.pop_front();
        }
        if sends > 0 && self.recent.len() + sends > self.rate as usize && !self.recent.is_empty() {
            self.stats.capped += 1;
            self.rules[i].capped += 1;
            return Ok(false);
        }
        let mut went = false;
        for p in plan {
            match p {
                Step::Noop => {}
                Step::Send(list) => {
                    for a in list {
                        match act.act(&self.scope, &a) {
                            Ok(()) => {
                                self.recent.push_back(now);
                                self.stats.actions += 1;
                                self.rules[i].refused_row = 0;
                                went = true;
                                match &a {
                                    Act::Down(c) => {
                                        if !self.down.contains(c) {
                                            self.down.push(c.clone());
                                        }
                                    }
                                    Act::Up(c) => self.down.retain(|d| d != c),
                                    Act::Move { at } => self.rules[i].last_move = Some(*at),
                                    _ => {}
                                }
                            }
                            Err(ActError::Stopped) => {
                                self.finish(End::Stopped, now, act);
                                return Ok(went);
                            }
                            Err(ActError::Busy(_)) => {
                                // The guard saw the user or the window go: pause, try again later.
                                self.pause_for(PauseWhy::User, now, act);
                                return Ok(went);
                            }
                            Err(ActError::Refused(m)) => {
                                self.stats.refused += 1;
                                self.rules[i].refused_row += 1;
                                if self.rules[i].refused_row >= limits.max_refusals {
                                    return Err(format!("rule {}: refused {} times in a row: {m}", i + 1, limits.max_refusals));
                                }
                                break;
                            }
                        }
                    }
                }
                Step::Hold(chord, for_ms) => match act.act(&self.scope, &Act::Down(chord.clone())) {
                    Ok(()) => {
                        self.recent.push_back(now);
                        self.stats.actions += 1;
                        went = true;
                        match for_ms {
                            Some(ms) => {
                                // Released by the pending step, or at the end if it comes first.
                                if !self.down.contains(&chord) {
                                    self.down.push(chord.clone());
                                }
                                self.pending.push(Pending {
                                    due_us: now + ms * 1000,
                                    rule: i,
                                    rest: vec![Action::Up(chord)],
                                });
                            }
                            None => self.rules[i].held.push(chord),
                        }
                    }
                    Err(ActError::Stopped) => {
                        self.finish(End::Stopped, now, act);
                        return Ok(went);
                    }
                    Err(ActError::Busy(_)) => {
                        self.pause_for(PauseWhy::User, now, act);
                        return Ok(went);
                    }
                    Err(ActError::Refused(m)) => {
                        self.stats.refused += 1;
                        return Err(format!("rule {}: could not hold {chord}: {m}", i + 1));
                    }
                },
                Step::Set(k, v) => {
                    self.env[k] = v;
                    went = true;
                }
                Step::Note(t) => {
                    if self.notes.len() < 20 {
                        self.notes.push(clip(&t, 200));
                    }
                    went = true;
                }
                Step::End(e) => {
                    if counts {
                        self.rules[i].fired += 1;
                        self.rules[i].last_fire_us = Some(now);
                    }
                    self.finish(e, now, act);
                    return Ok(true);
                }
                Step::Wait(_) => {}
                Step::Later(d, rest) => {
                    self.pending.push(Pending {
                        due_us: now + d * 1000,
                        rule: i,
                        rest,
                    });
                    went = true;
                }
            }
        }
        if went && counts {
            let r = &mut self.rules[i];
            r.fired += 1;
            r.last_fire_us = Some(now);
            if self.log_fires {
                self.fire_log.push((now, i));
            }
            if let Some(m) = self.ast.rules[i].max
                && r.fired >= m
            {
                self.retire(i, "max", act);
            }
        }
        Ok(went)
    }
}

/// Rules whose actions repeat harmlessly every tick (hold, move, set) need no cooldown.
fn only_soft(actions: &[Action]) -> bool {
    actions
        .iter()
        .all(|a| matches!(a, Action::Hold { for_ms: None, .. } | Action::Move(_) | Action::Set(..)))
}

enum Step {
    Noop,
    Send(Vec<Act>),
    Hold(String, Option<u64>),
    Set(usize, Value),
    Note(String),
    End(End),
    Wait(u64),
    Later(u64, Vec<Action>),
}

impl Step {
    fn cost(&self) -> usize {
        match self {
            // A caret move and its delete count as one action.
            Step::Send(v) => v.iter().filter(|a| !matches!(a, Act::Caret { .. })).count().max(1),
            Step::Hold(..) => 1,
            _ => 0,
        }
    }
}

fn mix(h: &mut DefaultHasher, v: &Value) {
    match v {
        Value::None => 0u8.hash(h),
        Value::Bool(b) => b.hash(h),
        Value::Num(n) => n.to_bits().hash(h),
        Value::Str(s) => s.hash(h),
        Value::Thing(t) => {
            t.rect.hash(h);
            t.text.hash(h);
            t.value.hash(h);
            t.enabled.hash(h);
        }
    }
}

impl<'a> Ev<'a> {
    fn new(p: &'a mut Program, s: &'a mut dyn Sensors, now: u64, st: ScopeState) -> Ev<'a> {
        Ev {
            p,
            s,
            now,
            st,
            fp: DefaultHasher::new(),
            timed: false,
        }
    }

    /// The scope as a screen rectangle (window, or the program's region).
    fn scope_rect(&self) -> Rect {
        match self.p.scope.region {
            Some(r) => r.intersect(&self.st.rect).unwrap_or(r),
            None => self.st.rect,
        }
    }

    fn region(&self, r: &Region) -> Option<Rect> {
        let sr = self.scope_rect();
        match r {
            Region::All => Some(sr),
            Region::Rect(m) => self.p.scope.frame.rect_to_screen(*m).intersect(&sr),
        }
    }

    /// A sensed thing into the model's coordinates; password values never pass.
    fn model(&self, mut t: Thing) -> Thing {
        t.rect = self.p.scope.frame.rect_from_screen(t.rect);
        let k = self.p.scope.frame.scale;
        t.vel = (t.vel.0 / k, t.vel.1 / k);
        if t.password {
            t.value = None;
        }
        t
    }

    fn sensed(&mut self, v: Value) -> Value {
        mix(&mut self.fp, &v);
        v
    }

    fn elem(&mut self, q: &ElemRef) -> Option<Thing> {
        let key = format!("el:{q}");
        if let Some(Value::Thing(t)) = self.p.memo.get(&key) {
            return Some((**t).clone());
        }
        if let Some(Value::None) = self.p.memo.get(&key) {
            return None;
        }
        let t = self.s.element(&self.p.scope, q).map(|t| self.model(t));
        self.p
            .memo
            .insert(key, t.clone().map(|t| Value::Thing(Box::new(t))).unwrap_or(Value::None));
        t
    }

    fn eval(&mut self, e: &Expr) -> ER<Value> {
        Ok(match e {
            Expr::None => Value::None,
            Expr::Num(n) => Value::Num(*n),
            Expr::Str(s) => Value::Str(s.clone()),
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Var(k) => {
                let k = *k;
                if self.p.ast.slots[k].var {
                    let v = self.p.env[k].clone();
                    mix(&mut self.fp, &v);
                    v
                } else {
                    if self.p.env_tick[k] != self.p.tick_no {
                        let ex = self.p.ast.slots[k].expr.clone();
                        let v = self.eval(&ex)?;
                        self.p.env[k] = v;
                        self.p.env_tick[k] = self.p.tick_no;
                    } else {
                        let v = self.p.env[k].clone();
                        mix(&mut self.fp, &v);
                    }
                    self.p.env[k].clone()
                }
            }
            Expr::Builtin(b) => match b {
                Builtin::T => {
                    let v = Value::Num(self.now.saturating_sub(self.p.armed_us) as f64 / 1e6);
                    if self.timed {
                        mix(&mut self.fp, &v);
                    }
                    v
                }
                Builtin::Clock => {
                    let (h, m, _) = self.s.clock();
                    Value::Str(format!("{h:02}:{m:02}"))
                }
                Builtin::Hour => Value::Num(self.s.clock().0 as f64),
                Builtin::Minute => Value::Num(self.s.clock().1 as f64),
                Builtin::Second => Value::Num(self.s.clock().2 as f64),
                Builtin::Pointer => match self.s.pointer() {
                    Some((x, y)) => {
                        let t = self.model(Thing::at(Rect::new(x, y, 1, 1)));
                        Value::Thing(Box::new(t))
                    }
                    None => Value::None,
                },
            },
            Expr::Elem(q) => {
                let v = self.elem(q).map(|t| Value::Thing(Box::new(t))).unwrap_or(Value::None);
                self.sensed(v)
            }
            Expr::Sensor(sn) => {
                let v = self.sensor(sn)?;
                self.sensed(v)
            }
            Expr::Field(inner, f) => {
                let v = self.eval(inner)?;
                field(&v, *f)?
            }
            Expr::Not(x) => Value::Bool(!self.eval(x)?.truthy()),
            Expr::Neg(x) => match self.eval(x)? {
                Value::Num(n) => Value::Num(-n),
                Value::None => Value::None,
                v => return Err(format!("cannot negate {}", v.type_name())),
            },
            Expr::Bin(op, a, b) => {
                match op {
                    BinOp::And => {
                        let l = self.eval(a)?;
                        if !l.truthy() {
                            return Ok(Value::Bool(false));
                        }
                        return Ok(Value::Bool(self.eval(b)?.truthy()));
                    }
                    BinOp::Or => {
                        let l = self.eval(a)?;
                        if l.truthy() {
                            return Ok(Value::Bool(true));
                        }
                        return Ok(Value::Bool(self.eval(b)?.truthy()));
                    }
                    _ => {}
                }
                let l = self.eval(a)?;
                let r = self.eval(b)?;
                binop(*op, l, r)?
            }
            Expr::Call(f, args) => {
                let mut v = Vec::with_capacity(args.len());
                for a in args {
                    v.push(self.eval(a)?);
                }
                call(*f, &v)?
            }
            Expr::Inside(a, r) => {
                let v = self.eval(a)?;
                let Value::Thing(t) = v else {
                    return Ok(Value::Bool(false));
                };
                let (cx, cy) = t.rect.center();
                Value::Bool(match r {
                    Region::All => true,
                    Region::Rect(m) => m.contains(cx, cy),
                })
            }
            Expr::Changed(site, x) => {
                let v = self.eval(x)?;
                let tick = self.p.tick_no;
                match &mut self.p.sites[*site] {
                    Site::Changed { tick: t, result, .. } if *t == tick => Value::Bool(*result),
                    slot => {
                        let prev = match slot {
                            Site::Changed { prev, .. } => prev.take(),
                            _ => None,
                        };
                        let result = prev.as_ref().is_some_and(|p| *p != v);
                        *slot = Site::Changed {
                            prev: Some(v),
                            tick,
                            result,
                        };
                        Value::Bool(result)
                    }
                }
            }
            Expr::Interp(parts) => {
                let mut s = String::new();
                for p in parts {
                    match p {
                        Part::Lit(l) => s.push_str(l),
                        Part::Expr(e) => s.push_str(&self.eval(e)?.show()),
                    }
                }
                Value::Str(s)
            }
        })
    }

    fn sensor(&mut self, sn: &Sensor) -> ER<Value> {
        Ok(match sn {
            Sensor::Text(ElemTarget::Elem(q)) => match self.elem(q) {
                Some(t) if t.password => Value::None,
                Some(t) => Value::Str(t.value.filter(|v| !v.is_empty()).unwrap_or(t.text)),
                None => Value::None,
            },
            Sensor::Text(ElemTarget::Region(r)) => {
                let Some(rect) = self.region(r) else { return Ok(Value::None) };
                let key = format!("text:{rect:?}");
                if let Some(v) = self.p.memo.get(&key) {
                    return Ok(v.clone());
                }
                let v = self.s.text_in(&self.p.scope, rect).map(Value::Str).unwrap_or(Value::None);
                self.p.memo.insert(key, v.clone());
                v
            }
            Sensor::Value(q) => match self.elem(q) {
                Some(t) if t.password => Value::None,
                Some(t) => Value::Str(t.value.unwrap_or_default()),
                None => Value::None,
            },
            Sensor::Exists(q) => Value::Bool(self.elem(q).is_some()),
            Sensor::Enabled(q) => Value::Bool(self.elem(q).is_some_and(|t| t.enabled)),
            Sensor::Checked(q) => Value::Bool(self.elem(q).is_some_and(|t| t.checked)),
            Sensor::Focused(q) => Value::Bool(self.elem(q).is_some_and(|t| t.focused)),
            Sensor::Dialog(title) => match self.s.dialog(&self.p.scope, title) {
                Some(t) => Value::Thing(Box::new(self.model(t))),
                None => Value::None,
            },
            Sensor::Blob {
                color,
                tol,
                region,
                min,
                pick,
                site,
            } => {
                let Some(rect) = self.region(region) else { return Ok(Value::None) };
                let key = format!("blob:{site}");
                if let Some(v) = self.p.memo.get(&key) {
                    return Ok(v.clone());
                }
                let mut v = self.s.blobs(&self.p.scope, *color, *tol, rect, *min);
                let ptr = self.s.pointer();
                let best = match pick {
                    Pick::Largest => v.iter().max_by_key(|t| t.count).cloned(),
                    Pick::Leftmost => v.iter().min_by_key(|t| t.rect.x).cloned(),
                    Pick::Rightmost => v.iter().max_by_key(|t| t.rect.right()).cloned(),
                    Pick::Top => v.iter().min_by_key(|t| t.rect.y).cloned(),
                    Pick::Bottom => v.iter().max_by_key(|t| t.rect.bottom()).cloned(),
                    Pick::Nearest => {
                        let (px, py) = ptr.unwrap_or(rect.center());
                        v.sort_by_key(|t| {
                            let (cx, cy) = t.rect.center();
                            (cx - px).pow(2) + (cy - py).pow(2)
                        });
                        v.first().cloned()
                    }
                };
                let frame_us = self.s.frame_us();
                let out = match best {
                    None => {
                        self.p.sites[*site] = Site::Blob {
                            prev: None,
                            vel: match &self.p.sites[*site] {
                                Site::Blob { vel, .. } => *vel,
                                _ => (0.0, 0.0),
                            },
                        };
                        Value::None
                    }
                    Some(t) => {
                        let mut t = self.model(t);
                        let (prev, mut vel) = match &self.p.sites[*site] {
                            Site::Blob { prev, vel } => (*prev, *vel),
                            _ => (None, (0.0, 0.0)),
                        };
                        let mut keep = prev;
                        if t.vel != (0.0, 0.0) {
                            vel = t.vel;
                            keep = Some((t.rect, frame_us));
                        } else if let Some((pr, pt)) = prev {
                            if frame_us > pt {
                                let similar = (t.rect.w - pr.w).abs() <= (pr.w / 3).max(6) && (t.rect.h - pr.h).abs() <= (pr.h / 3).max(6);
                                let dt = (frame_us - pt) as f64 / 1e6;
                                let (cx, cy) = t.rect.center();
                                let (px, py) = pr.center();
                                let raw = ((cx - px) as f64 / dt, (cy - py) as f64 / dt);
                                if similar && raw.0.abs() < 20_000.0 && raw.1.abs() < 20_000.0 {
                                    vel = if vel == (0.0, 0.0) {
                                        raw
                                    } else {
                                        (0.5 * raw.0 + 0.5 * vel.0, 0.5 * raw.1 + 0.5 * vel.1)
                                    };
                                }
                                keep = Some((t.rect, frame_us));
                            }
                        } else {
                            keep = Some((t.rect, frame_us));
                        }
                        self.p.sites[*site] = Site::Blob { prev: keep, vel };
                        t.vel = vel;
                        Value::Thing(Box::new(t))
                    }
                };
                self.p.memo.insert(key, out.clone());
                out
            }
            Sensor::Thing { region, .. } => {
                let Some(rect) = self.region(region) else { return Ok(Value::None) };
                match self.s.things_in(&self.p.scope, rect).into_iter().next() {
                    Some(t) => Value::Thing(Box::new(self.model(t))),
                    None => Value::None,
                }
            }
            Sensor::Diff(region) => {
                let Some(rect) = self.region(region) else { return Ok(Value::None) };
                let Some(now) = self.s.pixels(&self.p.scope, rect) else {
                    return Ok(Value::None);
                };
                match self.p.diff_base.get(&rect) {
                    None => {
                        self.p.diff_base.insert(rect, now);
                        Value::Num(0.0)
                    }
                    Some(base) if base.len() == now.len() && !now.is_empty() => {
                        let n = base.iter().zip(&now).filter(|(a, b)| a != b).count();
                        Value::Num(n as f64 / now.len() as f64)
                    }
                    Some(_) => Value::Num(1.0),
                }
            }
            Sensor::Key(k) => self.s.key_down(k).map(Value::Bool).unwrap_or(Value::None),
        })
    }

    fn point(&mut self, p: &Pos) -> ER<Option<(i32, i32)>> {
        let (x, y) = match p {
            Pos::At(e) => match self.eval(e)? {
                Value::Thing(t) => {
                    let (cx, cy) = (t.rect.x as f64 + t.rect.w as f64 / 2.0, t.rect.y as f64 + t.rect.h as f64 / 2.0);
                    (cx, cy)
                }
                Value::None => return Ok(None),
                v => return Err(format!("a position must be a thing or x, y, not {}", v.type_name())),
            },
            Pos::Xy(a, b) => match (self.eval(a)?, self.eval(b)?) {
                (Value::Num(x), Value::Num(y)) => (x, y),
                (Value::None, _) | (_, Value::None) => return Ok(None),
                (a, b) => return Err(format!("x, y must be numbers, not {} and {}", a.type_name(), b.type_name())),
            },
        };
        let at = self.p.scope.frame.to_screen(x, y);
        let r = self.scope_rect();
        if !r.contains(at.0, at.1) {
            return Err(format!(
                "point {},{} is outside {}{}",
                num(x),
                num(y),
                self.p.scope.label,
                if self.p.scope.region.is_some() { "'s program region" } else { "" }
            ));
        }
        Ok(Some(at))
    }

    fn field_target(&mut self, q: &ElemRef) -> ER<Option<(FieldTarget, Thing)>> {
        let Some(t) = self.elem(q) else { return Ok(None) };
        if t.password {
            return Err(format!("{q} is a password field: programs never type there"));
        }
        let rect = self.p.scope.frame.rect_to_screen(t.rect);
        Ok(Some((
            FieldTarget {
                query: q.clone(),
                r: t.r,
                rect,
            },
            t,
        )))
    }

    fn text(&mut self, e: &Expr, max: usize) -> ER<String> {
        let s = self.eval(e)?.show();
        if s.chars().count() > max {
            return Err(format!("text of {} characters; at most {max} per action", s.chars().count()));
        }
        Ok(s)
    }

    fn resolve(&mut self, rule: usize, a: &Action) -> ER<Step> {
        let max_chars = 200;
        Ok(match a {
            Action::Press { chord, field } => {
                let field = match field {
                    Some(q) => match self.field_target(q)? {
                        Some((f, _)) => Some(f),
                        None => return Ok(Step::Noop),
                    },
                    None => None,
                };
                Step::Send(vec![Act::Press {
                    chord: chord.clone(),
                    field,
                }])
            }
            Action::Down(c) => Step::Send(vec![Act::Down(c.clone())]),
            Action::Up(c) => Step::Send(vec![Act::Up(c.clone())]),
            Action::Hold { chord, for_ms } => {
                if for_ms.is_none() && self.p.rules[rule].held.contains(chord) {
                    Step::Noop
                } else {
                    Step::Hold(chord.clone(), *for_ms)
                }
            }
            Action::Type { text, field } => {
                let field = match field {
                    Some(q) => match self.field_target(q)? {
                        Some((f, _)) => Some(f),
                        None => return Ok(Step::Noop),
                    },
                    None => None,
                };
                let text = self.text(text, max_chars)?;
                if text.is_empty() {
                    return Ok(Step::Noop);
                }
                Step::Send(vec![Act::Type { text, field }])
            }
            Action::Click { pos, button, count } => match self.point(pos)? {
                Some(at) => Step::Send(vec![Act::Click {
                    at,
                    button: *button,
                    count: *count,
                }]),
                None => Step::Noop,
            },
            Action::Move(pos) => match self.point(pos)? {
                Some(at) if self.p.rules[rule].last_move == Some(at) => Step::Noop,
                Some(at) => Step::Send(vec![Act::Move { at }]),
                None => Step::Noop,
            },
            Action::Scroll { dx, dy, at } => {
                let at = match at {
                    Some(p) => match self.point(p)? {
                        Some(a) => a,
                        None => return Ok(Step::Noop),
                    },
                    None => self.scope_rect().center(),
                };
                Step::Send(vec![Act::Scroll { at, dx: *dx, dy: *dy }])
            }
            Action::Gesture { spec, at } => {
                let anchor = match at {
                    Some(p) => match self.point(p)? {
                        Some(a) => Some(self.p.scope.frame.from_screen(a.0, a.1)),
                        None => return Ok(Step::Noop),
                    },
                    None => None,
                };
                let g = skyclimb_input::gesture::parse(spec, anchor.map(|(x, y)| skyclimb_input::Pt::new(x, y)))?;
                let fr = self.p.scope.frame;
                let spec = g.to_spec(
                    |p| {
                        let (x, y) = (fr.origin.0 as f64 + p.x * fr.scale, fr.origin.1 as f64 + p.y * fr.scale);
                        skyclimb_input::Pt::new(x, y)
                    },
                    fr.scale,
                    fr.scale,
                );
                Step::Send(vec![Act::Gesture(spec)])
            }
            Action::Caret { field, index, select } => {
                let Some((f, _)) = self.field_target(field)? else {
                    return Ok(Step::Noop);
                };
                let (Value::Num(i), Value::Num(n)) = (self.eval(index)?, self.eval(select)?) else {
                    return Ok(Step::Noop);
                };
                Step::Send(vec![Act::Caret {
                    field: f,
                    index: i.max(0.0) as usize,
                    select: n.max(0.0) as usize,
                    expect: None,
                }])
            }
            Action::Delete { needle, field, all } => {
                let Some((f, t)) = self.field_target(field)? else {
                    return Ok(Step::Noop);
                };
                let needle = self.eval(needle)?.show();
                let value = t.value.clone().unwrap_or_default();
                if needle.is_empty() {
                    return Err("delete needs the text to delete".into());
                }
                let mut hits = occurrences(&value, &needle);
                if hits.is_empty() {
                    return Ok(Step::Noop);
                }
                if !*all {
                    hits.truncate(1);
                }
                // From the last to the first, so the earlier indices stay right.
                let mut v = Vec::new();
                for (index, len) in hits.into_iter().rev().take(16) {
                    v.push(Act::Caret {
                        field: f.clone(),
                        index,
                        select: len,
                        expect: Some(needle.clone()),
                    });
                    v.push(Act::Press {
                        chord: "delete".into(),
                        field: None,
                    });
                }
                Step::Send(v)
            }
            Action::Wait(d) => Step::Wait(*d),
            Action::Set(k, e) => {
                let v = self.eval(e)?;
                Step::Set(*k, v)
            }
            Action::Stop(m) => {
                let m = match m {
                    Some(e) => Some(self.text(e, 300)?),
                    None => None,
                };
                Step::End(End::Done(m))
            }
            Action::Wake(m) => {
                let m = match m {
                    Some(e) => self.text(e, 300)?,
                    None => format!("rule {} fired", rule + 1),
                };
                Step::End(End::Woke(m))
            }
            Action::Note(e) => Step::Note(self.text(e, 300)?),
        })
    }
}

/// Grapheme index and grapheme length of each occurrence of `needle` in `text`.
pub fn occurrences(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let cl = skyclimb_input::text::clusters(text);
    let chars: Vec<char> = text.chars().collect();
    let graphemes: Vec<String> = cl.iter().map(|r| chars[r.clone()].iter().collect()).collect();
    let n_cl = skyclimb_input::text::clusters(needle);
    let n_chars: Vec<char> = needle.chars().collect();
    let want: Vec<String> = n_cl.iter().map(|r| n_chars[r.clone()].iter().collect()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + want.len() <= graphemes.len() {
        if graphemes[i..i + want.len()] == want[..] {
            out.push((i, want.len()));
            i += want.len();
        } else {
            i += 1;
        }
    }
    out
}

fn field(v: &Value, f: Field) -> ER<Value> {
    let t = match v {
        Value::None => return Ok(Value::None),
        Value::Thing(t) => t,
        Value::Str(s) if f == Field::Text || f == Field::Value => return Ok(Value::Str(s.clone())),
        o => return Err(format!("{} has no fields (only things do)", o.type_name())),
    };
    let r = t.rect;
    let n = |x: i32| Value::Num(x as f64);
    Ok(match f {
        Field::X => Value::Num(r.x as f64 + r.w as f64 / 2.0),
        Field::Y => Value::Num(r.y as f64 + r.h as f64 / 2.0),
        Field::Left => n(r.x),
        Field::Right => n(r.right()),
        Field::Top => n(r.y),
        Field::Bottom => n(r.bottom()),
        Field::W => n(r.w),
        Field::H => n(r.h),
        Field::Vx => Value::Num(t.vel.0),
        Field::Vy => Value::Num(t.vel.1),
        Field::Text => Value::Str(t.text.clone()),
        Field::Value => match &t.value {
            Some(v) => Value::Str(v.clone()),
            None => Value::None,
        },
        Field::Enabled => Value::Bool(t.enabled),
        Field::Checked => Value::Bool(t.checked),
        Field::Focused => Value::Bool(t.focused),
        Field::Count => Value::Num(t.count as f64),
    })
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.clone()),
        Value::Thing(t) => Some(t.value.clone().unwrap_or_else(|| t.text.clone())),
        Value::Num(n) => Some(num(*n)),
        _ => None,
    }
}

fn first_number(s: &str) -> Option<f64> {
    let mut start = None;
    let b: Vec<char> = s.chars().collect();
    for (i, c) in b.iter().enumerate() {
        if c.is_ascii_digit() {
            start = Some(if i > 0 && b[i - 1] == '-' { i - 1 } else { i });
            break;
        }
    }
    let st = start?;
    let mut end = st + 1;
    while end < b.len() && (b[end].is_ascii_digit() || b[end] == '.') {
        end += 1;
    }
    b[st..end].iter().collect::<String>().parse().ok()
}

fn as_num(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => s.trim().parse().ok().or_else(|| first_number(s)),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

fn binop(op: BinOp, l: Value, r: Value) -> ER<Value> {
    use Value as V;
    Ok(match op {
        BinOp::Add => match (&l, &r) {
            (V::Num(a), V::Num(b)) => V::Num(a + b),
            (V::Str(_), _) | (_, V::Str(_)) if l != V::None && r != V::None => V::Str(format!("{}{}", l.show(), r.show())),
            (V::None, _) | (_, V::None) => V::None,
            _ => return Err(format!("cannot add {} and {}", l.type_name(), r.type_name())),
        },
        BinOp::Sub | BinOp::Mul | BinOp::Div => match (as_num(&l), as_num(&r)) {
            (Some(a), Some(b)) => match op {
                BinOp::Sub => V::Num(a - b),
                BinOp::Mul => V::Num(a * b),
                _ if b == 0.0 => V::None,
                _ => V::Num(a / b),
            },
            _ if l == V::None || r == V::None => V::None,
            _ => return Err(format!("cannot do arithmetic with {} and {}", l.type_name(), r.type_name())),
        },
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            if l == V::None || r == V::None {
                return Ok(V::Bool(false));
            }
            let ord = match (&l, &r) {
                (V::Str(a), V::Str(b)) => match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
                    (Ok(x), Ok(y)) => x.partial_cmp(&y),
                    _ => Some(a.cmp(b)),
                },
                _ => match (as_num(&l), as_num(&r)) {
                    (Some(a), Some(b)) => a.partial_cmp(&b),
                    _ => return Err(format!("cannot compare {} with {}", l.type_name(), r.type_name())),
                },
            };
            let Some(o) = ord else { return Ok(V::Bool(false)) };
            V::Bool(match op {
                BinOp::Lt => o.is_lt(),
                BinOp::Le => o.is_le(),
                BinOp::Gt => o.is_gt(),
                _ => o.is_ge(),
            })
        }
        BinOp::Eq | BinOp::Ne => {
            let eq = match (&l, &r) {
                (V::None, V::None) => true,
                (V::None, _) | (_, V::None) => false,
                (V::Num(_), V::Str(_)) | (V::Str(_), V::Num(_)) => as_num(&l) == as_num(&r),
                (V::Thing(a), V::Str(s)) | (V::Str(s), V::Thing(a)) => a.value.as_ref().unwrap_or(&a.text) == s,
                (V::Bool(a), b) | (b, V::Bool(a)) => *a == b.truthy(),
                _ => l == r,
            };
            V::Bool(if op == BinOp::Eq { eq } else { !eq })
        }
        BinOp::Contains => match (text_of(&l), text_of(&r)) {
            (Some(a), Some(b)) => V::Bool(a.contains(&b)),
            _ => V::Bool(false),
        },
        BinOp::Matches => match (text_of(&l), text_of(&r)) {
            (Some(a), Some(p)) => V::Bool(glob(&p, &a)),
            _ => V::Bool(false),
        },
        BinOp::And | BinOp::Or => unreachable!("short-circuited"),
    })
}

fn call(f: Func, a: &[Value]) -> ER<Value> {
    use Value as V;
    let n = |v: &Value| as_num(v);
    Ok(match f {
        Func::Has => match (text_of(&a[0]), text_of(&a[1])) {
            (Some(x), Some(y)) => V::Bool(x.contains(&y)),
            _ => V::Bool(false),
        },
        Func::Count => match (text_of(&a[0]), text_of(&a[1])) {
            (Some(x), Some(y)) if !y.is_empty() => V::Num(occurrences(&x, &y).len() as f64),
            _ => V::Num(0.0),
        },
        Func::Index => match (text_of(&a[0]), text_of(&a[1])) {
            (Some(x), Some(y)) if !y.is_empty() => match occurrences(&x, &y).first() {
                Some((i, _)) => V::Num(*i as f64),
                None => V::None,
            },
            _ => V::None,
        },
        Func::Len => match text_of(&a[0]) {
            Some(x) => V::Num(skyclimb_input::text::clusters(&x).len() as f64),
            None => V::None,
        },
        Func::Abs => n(&a[0]).map(|x| V::Num(x.abs())).unwrap_or(V::None),
        Func::Round => n(&a[0]).map(|x| V::Num(x.round())).unwrap_or(V::None),
        Func::Min | Func::Max => match (n(&a[0]), n(&a[1])) {
            (Some(x), Some(y)) => V::Num(if f == Func::Min { x.min(y) } else { x.max(y) }),
            _ => V::None,
        },
        Func::Num => match &a[0] {
            V::Num(x) => V::Num(*x),
            v => text_of(v).and_then(|s| first_number(&s)).map(V::Num).unwrap_or(V::None),
        },
        Func::Dist => match (&a[0], &a[1]) {
            (V::Thing(x), V::Thing(y)) => {
                let (ax, ay) = (x.rect.x as f64 + x.rect.w as f64 / 2.0, x.rect.y as f64 + x.rect.h as f64 / 2.0);
                let (bx, by) = (y.rect.x as f64 + y.rect.w as f64 / 2.0, y.rect.y as f64 + y.rect.h as f64 / 2.0);
                V::Num(((ax - bx).powi(2) + (ay - by).powi(2)).sqrt())
            }
            (V::None, _) | (_, V::None) => V::None,
            (x, y) => match (n(x), n(y)) {
                (Some(p), Some(q)) => V::Num((p - q).abs()),
                _ => return Err("dist(a, b): two things or two numbers".into()),
            },
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occurrences_count_graphemes() {
        let s = "ab🔥c🏋️‍♂️🔥🥚";
        assert_eq!(occurrences(s, "🔥"), vec![(2, 1), (5, 1)]);
        assert_eq!(occurrences(s, "🥚"), vec![(6, 1)]);
        assert_eq!(occurrences("aaa", "aa"), vec![(0, 2)]);
    }

    #[test]
    fn compare_and_arith() {
        assert_eq!(binop(BinOp::Lt, Value::Num(1.0), Value::Num(2.0)).unwrap(), Value::Bool(true));
        assert_eq!(binop(BinOp::Lt, Value::None, Value::Num(2.0)).unwrap(), Value::Bool(false));
        assert_eq!(
            binop(BinOp::Eq, Value::Str("12".into()), Value::Num(12.0)).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            binop(BinOp::Add, Value::Str("n=".into()), Value::Num(3.0)).unwrap(),
            Value::Str("n=3".into())
        );
        assert_eq!(binop(BinOp::Div, Value::Num(1.0), Value::Num(0.0)).unwrap(), Value::None);
        assert!(binop(BinOp::Lt, Value::Thing(Box::default()), Value::Num(1.0)).is_err());
        assert_eq!(call(Func::Num, &[Value::Str("SCORE 510".into())]).unwrap(), Value::Num(510.0));
    }
}
