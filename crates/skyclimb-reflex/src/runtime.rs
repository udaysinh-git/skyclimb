//! Many programs: [`Core`] is the deterministic part (arm, tick, cancel, reports), [`Runtime`]
//! runs a `Core` on its own thread at a fixed tick with event-driven wake, the STOP hook, a
//! blocking wait and the `watch` command the engine hands over.

use crate::act::Actuator;
use crate::lang;
use crate::program::{End, Limits, Native, Program, Summary};
use crate::sense::{Scope, Sensors};
use skyclimb_input::StopSignal;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Which programs a cancel or wait means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Select {
    All,
    /// The most recently armed one still running.
    Last,
    Id(u32),
    Name(String),
}

impl Select {
    /// `r3`, `3`, `all`, `last`, or a name.
    pub fn parse(w: &str) -> Select {
        let w = w.trim();
        let l = w.to_ascii_lowercase();
        match l.as_str() {
            "all" | "any" | "*" | "" => Select::All,
            "last" | "that" | "latest" => Select::Last,
            _ => match l.trim_start_matches('r').parse::<u32>() {
                Ok(n) => Select::Id(n),
                Err(_) => Select::Name(w.to_string()),
            },
        }
    }

    fn matches(&self, p: &Program, last: Option<u32>) -> bool {
        match self {
            Select::All => true,
            Select::Last => Some(p.id) == last,
            Select::Id(n) => p.id == *n,
            Select::Name(n) => p.name.eq_ignore_ascii_case(n),
        }
    }
}

/// What `arm` tells the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Armed {
    pub id: u32,
    pub line: String,
}

pub struct Core {
    pub limits: Limits,
    programs: Vec<Program>,
    next_id: u32,
    /// Ended programs not yet handed to the model.
    outbox: VecDeque<Summary>,
    /// Ended programs, kept for `wait` on one that already ended.
    recent: VecDeque<Summary>,
    /// Fire times are logged (simulator).
    pub log_fires: bool,
    /// Fire times of ended programs (simulator).
    pub fire_log: Vec<(u32, u64, usize)>,
}

impl Core {
    pub fn new(limits: Limits) -> Core {
        Core {
            limits,
            programs: Vec::new(),
            next_id: 1,
            outbox: VecDeque::new(),
            recent: VecDeque::new(),
            log_fires: false,
            fire_log: Vec::new(),
        }
    }

    pub fn running(&self) -> usize {
        self.programs.len()
    }

    pub fn tick_hz(&self) -> u32 {
        self.programs.iter().map(|p| p.tick_hz).max().unwrap_or(self.limits.tick_hz)
    }

    pub fn arm(&mut self, src: &str, scope: Scope, now_us: u64, s: &mut dyn Sensors) -> Result<Armed, String> {
        self.arm_with(src, scope, now_us, s, None)
    }

    /// Arms a program whose body is `native`; `src` gives its header (name, life, rate) and may
    /// have no rules.
    pub fn arm_native(
        &mut self,
        src: &str,
        scope: Scope,
        now_us: u64,
        s: &mut dyn Sensors,
        native: Box<dyn Native>,
    ) -> Result<Armed, String> {
        self.arm_with(src, scope, now_us, s, Some(native))
    }

    fn arm_with(
        &mut self,
        src: &str,
        scope: Scope,
        now_us: u64,
        s: &mut dyn Sensors,
        native: Option<Box<dyn Native>>,
    ) -> Result<Armed, String> {
        if src.chars().count() > self.limits.max_src {
            return Err(format!("program too long: at most {} characters", self.limits.max_src));
        }
        if self.programs.len() >= self.limits.max_programs {
            return Err(format!(
                "{} programs already run (the most at once); stop one first: watch \"stop rN\"",
                self.programs.len()
            ));
        }
        let ast = match &native {
            // The header alone parses with a placeholder rule, taken out again.
            Some(_) => lang::parse(&format!("{src}\nevery 1h do note \"\"")).map(|mut a| {
                a.rules.clear();
                a
            }),
            None => lang::parse(src),
        }
        .map_err(|e| format!("not armed: {e}"))?;
        need_caps(&ast, s.caps())?;
        let id = self.next_id;
        let mut p = Program::new(id, ast, scope, now_us, &self.limits).map_err(|e| format!("not armed: {e}"))?;
        if let Some(n) = native {
            p.set_native(n);
        }
        p.log_fires = self.log_fires;
        s.begin(now_us);
        let warn = p.start(s).map_err(|e| format!("not armed: {e}"))?;
        self.next_id += 1;
        let life = p.life_us / 1_000_000;
        let body = if p.is_native() {
            "built-in player".to_string()
        } else {
            format!("{} rule{}", p.ast.rules.len(), if p.ast.rules.len() == 1 { "" } else { "s" })
        };
        let mut line = format!(
            "armed r{id} \"{}\" on {}: {body}, {} Hz, ends within {}:{:02}",
            p.name,
            p.scope.label,
            p.tick_hz,
            life / 60,
            life % 60
        );
        if p.needs_input() {
            line.push_str(&format!(
                ", acts only while {} is in front and pauses while the user uses it",
                p.scope.label
            ));
        }
        line.push('.');
        for w in warn {
            line.push_str(&format!(" Note: {w}."));
        }
        line.push_str(&format!(" Its end comes as a note; to sleep until then: watch \"wait r{id} 30s\"."));
        self.programs.push(p);
        Ok(Armed { id, line })
    }

    /// One evaluation of every program. Returns what ended in it.
    pub fn tick(&mut self, now_us: u64, s: &mut dyn Sensors, act: &mut dyn Actuator) -> Vec<Summary> {
        if self.programs.is_empty() {
            return Vec::new();
        }
        s.begin(now_us);
        for p in &mut self.programs {
            p.tick(now_us, s, act, &self.limits);
        }
        self.collect()
    }

    fn collect(&mut self) -> Vec<Summary> {
        let mut out = Vec::new();
        let mut keep = Vec::new();
        for mut p in std::mem::take(&mut self.programs) {
            if p.end.is_some() {
                if self.log_fires {
                    self.fire_log.extend(p.fire_log.drain(..).map(|(t, r)| (p.id, t, r)));
                }
                let s = p.summary();
                self.outbox.push_back(s.clone());
                self.recent.push_back(s.clone());
                while self.recent.len() > 32 {
                    self.recent.pop_front();
                }
                out.push(s);
            } else {
                keep.push(p);
            }
        }
        self.programs = keep;
        out
    }

    pub fn cancel(&mut self, sel: &Select, why: &str, now_us: u64, act: &mut dyn Actuator) -> Vec<Summary> {
        let last = self.programs.last().map(|p| p.id);
        for p in &mut self.programs {
            if sel.matches(p, last) {
                p.cancel(End::Cancelled(why.to_string()), now_us, act);
            }
        }
        self.collect()
    }

    /// The user's STOP: everything ends at once.
    pub fn stop_all(&mut self, now_us: u64, act: &mut dyn Actuator) -> Vec<Summary> {
        for p in &mut self.programs {
            p.cancel(End::Stopped, now_us, act);
        }
        self.collect()
    }

    /// Ended programs not yet reported, oldest first; they will not be reported again.
    pub fn take_reports(&mut self) -> Vec<Summary> {
        self.outbox.drain(..).collect()
    }

    /// Notes written with `note` by running programs.
    pub fn take_notes(&mut self) -> Vec<String> {
        let mut v = Vec::new();
        for p in &mut self.programs {
            for n in p.take_notes() {
                v.push(format!("r{} {}: {n}", p.id, p.name));
            }
        }
        v
    }

    /// Removes and returns the reports `sel` waits for, if those programs have all ended.
    fn take_ended(&mut self, sel: &Select, ids: &[u32]) -> Option<Vec<Summary>> {
        let running = self
            .programs
            .iter()
            .any(|p| ids.contains(&p.id) || matches!(sel, Select::Name(n) if p.name.eq_ignore_ascii_case(n)));
        if running {
            return None;
        }
        let pick = |s: &Summary| ids.contains(&s.id) || matches!(sel, Select::Name(n) if s.name.eq_ignore_ascii_case(n));
        let got: Vec<Summary> = self.recent.iter().filter(|s| pick(s)).cloned().collect();
        self.outbox.retain(|s| !pick(s));
        Some(got)
    }

    /// Status lines for the overlay, one per running program.
    pub fn status(&self, now_us: u64) -> Vec<String> {
        self.programs.iter().map(|p| p.status(now_us)).collect()
    }

    pub fn list(&self, now_us: u64) -> String {
        if self.programs.is_empty() {
            return "no program runs".into();
        }
        self.programs
            .iter()
            .map(|p| {
                let mut s = p.status(now_us);
                for r in &p.ast.rules {
                    s.push_str(&format!("\n  {}", crate::value::clip(&r.src, 80)));
                }
                s
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn ids(&self, sel: &Select) -> Vec<u32> {
        let last = self.programs.last().map(|p| p.id);
        let mut v: Vec<u32> = self.programs.iter().filter(|p| sel.matches(p, last)).map(|p| p.id).collect();
        if let Select::Id(n) = sel
            && !v.contains(n)
        {
            v.push(*n);
        }
        v
    }
}

/// Refuses a program that needs a sensor family the source does not have.
fn need_caps(p: &lang::Program, caps: crate::sense::Caps) -> Result<(), String> {
    use lang::{Expr, Sensor};
    fn walk(e: &Expr, f: &mut dyn FnMut(&Sensor)) {
        match e {
            Expr::Sensor(s) => f(s),
            Expr::Field(a, _) | Expr::Not(a) | Expr::Neg(a) | Expr::Changed(_, a) | Expr::Inside(a, _) => walk(a, f),
            Expr::Bin(_, a, b) => {
                walk(a, f);
                walk(b, f);
            }
            Expr::Call(_, v) => v.iter().for_each(|x| walk(x, f)),
            Expr::Interp(parts) => parts.iter().for_each(|p| {
                if let lang::Part::Expr(x) = p {
                    walk(x, f)
                }
            }),
            _ => {}
        }
    }
    let mut missing: Option<&'static str> = None;
    let mut check = |s: &Sensor| {
        let m = match s {
            Sensor::Blob { .. } | Sensor::Diff(_) | Sensor::Thing { .. } if !caps.pixels => Some("blob, thing and diff (no pixel sensor)"),
            Sensor::Text(lang::ElemTarget::Region(_)) if !caps.ocr => Some("text in a region (no OCR)"),
            Sensor::Key(_) if !caps.keys => Some("key (no key state)"),
            Sensor::Value(_) | Sensor::Exists(_) | Sensor::Enabled(_) | Sensor::Checked(_) | Sensor::Focused(_) | Sensor::Dialog(_)
                if !caps.uia =>
            {
                Some("element sensors (no UI Automation feed)")
            }
            _ => None,
        };
        if missing.is_none() {
            missing = m;
        }
    };
    let mut exprs: Vec<&Expr> = p.slots.iter().map(|s| &s.expr).collect();
    for r in &p.rules {
        if let lang::Trigger::When(c) | lang::Trigger::On(c) = &r.trigger {
            exprs.push(c);
        }
        if let Some(u) = &r.until {
            exprs.push(u);
        }
    }
    for e in exprs {
        walk(e, &mut check);
    }
    match missing {
        Some(m) => Err(format!("not armed: this engine cannot sense {m} yet")),
        None => Ok(()),
    }
}

// ------------------------------------------------------------------------------------------------
// The thread

type EndHook = Box<dyn Fn(&Summary) + Send + Sync>;
type StatusHook = Box<dyn Fn(&[String]) + Send + Sync>;

/// Called from the runtime thread, never with its lock held.
#[derive(Default)]
pub struct Hooks {
    /// A program ended (for a pipe event to the pop-up).
    pub on_end: Option<EndHook>,
    /// Status lines changed (at most once a second while programs run, and once when the last ends).
    pub on_status: Option<StatusHook>,
}

struct St {
    core: Core,
    sensors: Box<dyn Sensors>,
    act: Box<dyn Actuator>,
    poke: bool,
    tick: bool,
    quit: bool,
}

struct Shared {
    st: Mutex<St>,
    wake: Condvar,
    ended: Condvar,
    epoch: Instant,
    hooks: Hooks,
    /// For the ticker: programs run, and the tick period.
    active: AtomicBool,
    period_us: AtomicU64,
    quit: AtomicBool,
}

/// Wakes the runtime now (the sensor feed calls it when the screen changed).
#[derive(Clone)]
pub struct Poke(Arc<Shared>);

impl Poke {
    pub fn poke(&self) {
        let mut g = self.0.st.lock().unwrap_or_else(|p| p.into_inner());
        g.poke = true;
        drop(g);
        self.0.wake.notify_one();
    }
}

pub struct Runtime {
    sh: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    ticker: Option<JoinHandle<()>>,
}

impl Runtime {
    pub fn start(limits: Limits, sensors: Box<dyn Sensors>, act: Box<dyn Actuator>, stop: Option<StopSignal>, hooks: Hooks) -> Runtime {
        let sh = Arc::new(Shared {
            st: Mutex::new(St {
                core: Core::new(limits),
                sensors,
                act,
                poke: false,
                tick: false,
                quit: false,
            }),
            wake: Condvar::new(),
            ended: Condvar::new(),
            epoch: Instant::now(),
            hooks,
            active: AtomicBool::new(false),
            period_us: AtomicU64::new(16_667),
            quit: AtomicBool::new(false),
        });
        let sh2 = sh.clone();
        let thread = std::thread::Builder::new()
            .name("skyclimb-reflex".into())
            .spawn(move || run(sh2, stop))
            .ok();
        let sh3 = sh.clone();
        let ticker = std::thread::Builder::new()
            .name("skyclimb-reflex-tick".into())
            .spawn(move || ticker(sh3))
            .ok();
        Runtime { sh, thread, ticker }
    }

    fn now(&self) -> u64 {
        self.sh.epoch.elapsed().as_micros() as u64
    }

    /// Microseconds on the runtime's clock (scene times use it).
    pub fn clock_us(&self) -> u64 {
        self.now()
    }

    pub fn poke_handle(&self) -> Poke {
        Poke(self.sh.clone())
    }

    pub fn poke(&self) {
        self.poke_handle().poke();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.sh.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn arm(&self, src: &str, scope: Scope) -> Result<Armed, String> {
        self.arm_with(src, scope, None)
    }

    /// Arms a program with a native body (see [`Native`]).
    pub fn arm_native(&self, src: &str, scope: Scope, native: Box<dyn Native>) -> Result<Armed, String> {
        self.arm_with(src, scope, Some(native))
    }

    fn arm_with(&self, src: &str, scope: Scope, native: Option<Box<dyn Native>>) -> Result<Armed, String> {
        let now = self.now();
        let mut g = self.lock();
        let St { core, sensors, .. } = &mut *g;
        let r = core.arm_with(src, scope, now, sensors.as_mut(), native);
        // Evaluate at once, and start the ticker.
        g.poke = true;
        if r.is_ok() {
            self.sh
                .period_us
                .store(1_000_000 / g.core.tick_hz().max(1) as u64, Ordering::SeqCst);
            self.sh.active.store(true, Ordering::SeqCst);
        }
        drop(g);
        self.sh.wake.notify_one();
        r
    }

    pub fn cancel(&self, sel: &Select, why: &str) -> Vec<Summary> {
        let now = self.now();
        let mut g = self.lock();
        let St { core, act, .. } = &mut *g;
        let v = core.cancel(sel, why, now, act.as_mut());
        let status = core.status(now);
        drop(g);
        self.ended(&v, Some(status));
        v
    }

    /// STOP: every program ends now. The engine calls this from its stop path as well; the thread
    /// also notices a stop signal by itself within one tick.
    pub fn stop_all(&self) -> Vec<Summary> {
        let now = self.now();
        let mut g = self.lock();
        let St { core, act, .. } = &mut *g;
        let v = core.stop_all(now, act.as_mut());
        drop(g);
        self.ended(&v, Some(Vec::new()));
        v
    }

    fn ended(&self, v: &[Summary], status: Option<Vec<String>>) {
        if v.is_empty() {
            return;
        }
        self.sh.ended.notify_all();
        if let Some(h) = &self.sh.hooks.on_end {
            v.iter().for_each(h);
        }
        if let (Some(h), Some(st)) = (&self.sh.hooks.on_status, status) {
            h(&st);
        }
    }

    /// Lines for the model's next tool result: ended programs and notes, each once.
    pub fn take_reports(&self) -> Vec<String> {
        let mut g = self.lock();
        let mut v: Vec<String> = g.core.take_notes();
        v.extend(g.core.take_reports().iter().map(|s| s.line()));
        v
    }

    pub fn list(&self) -> String {
        let now = self.now();
        self.lock().core.list(now)
    }

    pub fn running(&self) -> usize {
        self.lock().core.running()
    }

    /// Blocks until the selected programs have ended or `timeout` passes (capped by the limits).
    /// The reports it returns are not reported again.
    pub fn wait(&self, sel: &Select, timeout: Duration) -> String {
        let now = self.now();
        let mut g = self.lock();
        let cap = Duration::from_millis(g.core.limits.max_wait_ms);
        let timeout = timeout.min(cap);
        let ids = g.core.ids(sel);
        if ids.is_empty() && !matches!(sel, Select::Name(_)) {
            let _ = now;
            return "no program to wait for".into();
        }
        let until = Instant::now() + timeout;
        loop {
            if let Some(v) = g.core.take_ended(sel, &ids) {
                if v.is_empty() {
                    return format!("no program {}", show_sel(sel));
                }
                return v.iter().map(|s| s.line()).collect::<Vec<_>>().join("\n");
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let now = self.now();
                let st = g.core.status(now);
                let mine: Vec<&String> = st.iter().filter(|l| ids.iter().any(|i| l.starts_with(&format!("r{i} ")))).collect();
                return format!(
                    "still running after {:.0} s: {}",
                    timeout.as_secs_f64(),
                    mine.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("; ")
                );
            }
            g = self
                .sh
                .ended
                .wait_timeout(g, left)
                .map(|(g, _)| g)
                .unwrap_or_else(|p| p.into_inner().0);
        }
    }

    /// The value of a `watch` step: a program to arm, or `wait [rN|all|NAME] [DUR]`,
    /// `stop [rN|all|last|NAME]`, `list`. `scope` is asked for only when arming.
    pub fn command(&self, value: &str, scope: impl FnOnce() -> Result<Scope, String>) -> Result<String, String> {
        let v = value.trim();
        let mut words = v.split_whitespace();
        let first = words.next().unwrap_or("").to_ascii_lowercase();
        match first.as_str() {
            "wait" => {
                let mut sel = Select::All;
                let mut t = Duration::from_secs(30);
                for w in words {
                    match parse_dur(w) {
                        Some(d) => t = d,
                        None => sel = Select::parse(w),
                    }
                }
                Ok(self.wait(&sel, t))
            }
            "stop" | "cancel" if v.split_whitespace().count() <= 2 && !v.contains(" do ") => {
                let sel = Select::parse(words.next().unwrap_or("all"));
                let ended = self.cancel(&sel, "the model stopped it");
                if ended.is_empty() {
                    Ok(format!("no running program {}", show_sel(&sel)))
                } else {
                    Ok(ended.iter().map(|s| s.line()).collect::<Vec<_>>().join("\n"))
                }
            }
            "list" | "status" if v.split_whitespace().count() == 1 => Ok(self.list()),
            _ => {
                let sc = scope()?;
                self.arm(v, sc).map(|a| a.line)
            }
        }
    }

    /// Stops the thread (releasing held keys of running programs).
    pub fn shutdown(&mut self) {
        {
            let mut g = self.lock();
            g.quit = true;
        }
        self.sh.quit.store(true, Ordering::SeqCst);
        self.sh.wake.notify_one();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.ticker.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn show_sel(s: &Select) -> String {
    match s {
        Select::All => "at all".into(),
        Select::Last => "(last)".into(),
        Select::Id(n) => format!("r{n}"),
        Select::Name(n) => format!("named {n}"),
    }
}

/// `30s`, `500ms`, `2m`, or a bare number of seconds.
pub fn parse_dur(w: &str) -> Option<Duration> {
    let w = w.trim().to_ascii_lowercase();
    let split = w.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(w.len());
    let (n, u) = w.split_at(split);
    let n: f64 = n.parse().ok()?;
    let ms = match u {
        "" | "s" | "sec" => n * 1000.0,
        "ms" => n,
        "m" | "min" => n * 60_000.0,
        _ => return None,
    };
    Some(Duration::from_millis(ms as u64))
}

/// Wakes the scheduler at each tick deadline with a high-resolution waitable timer (a condvar
/// timeout on Windows can overshoot to the 15.6 ms system tick). Idle while no program runs.
fn ticker(sh: Arc<Shared>) {
    let mut timer = skyclimb_input::sys::timer::HiResTimer::new();
    let mut next = Instant::now();
    loop {
        if sh.quit.load(Ordering::SeqCst) {
            return;
        }
        if !sh.active.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            next = Instant::now();
            continue;
        }
        let p = Duration::from_micros(sh.period_us.load(Ordering::SeqCst).max(1000));
        next += p;
        let now = Instant::now();
        if next < now {
            next = now + p;
        }
        timer.wait_until(next);
        let mut g = sh.st.lock().unwrap_or_else(|p| p.into_inner());
        g.tick = true;
        drop(g);
        sh.wake.notify_one();
    }
}

fn run(sh: Arc<Shared>, stop: Option<StopSignal>) {
    let stops = stop.as_ref().map(|s| s.subscribe());
    let mut last_status = Instant::now() - Duration::from_secs(10);
    let mut last_lines: Vec<String> = Vec::new();
    loop {
        let mut g = sh.st.lock().unwrap_or_else(|p| p.into_inner());
        // Sleep until the ticker or a poke wakes us; the timeout only bounds how late a STOP
        // that comes with no program event is seen.
        loop {
            if g.quit {
                let now = sh.epoch.elapsed().as_micros() as u64;
                let St { core, act, .. } = &mut *g;
                core.cancel(&Select::All, "skyclimb is shutting down", now, act.as_mut());
                return;
            }
            if g.poke || g.tick {
                g.poke = false;
                g.tick = false;
                break;
            }
            let running = g.core.running() > 0;
            g = sh
                .wake
                .wait_timeout(g, Duration::from_millis(if running { 50 } else { 250 }))
                .map(|(g, _)| g)
                .unwrap_or_else(|p| p.into_inner().0);
            if running && stop.as_ref().is_some_and(|s| s.is_set()) {
                break;
            }
        }
        let now = sh.epoch.elapsed().as_micros() as u64;
        let stopped = stop.as_ref().is_some_and(|s| s.is_set()) || stops.as_ref().is_some_and(|r| r.try_iter().count() > 0);
        let St { core, sensors, act, .. } = &mut *g;
        let ended = if stopped && core.running() > 0 {
            core.stop_all(now, act.as_mut())
        } else {
            core.tick(now, sensors.as_mut(), act.as_mut())
        };
        let lines = core.status(now);
        let hz = core.tick_hz().max(1) as u64;
        sh.period_us.store(1_000_000 / hz, Ordering::SeqCst);
        sh.active.store(core.running() > 0, Ordering::SeqCst);
        drop(g);
        if !ended.is_empty() {
            sh.ended.notify_all();
            if let Some(h) = &sh.hooks.on_end {
                ended.iter().for_each(h);
            }
        }
        if let Some(h) = &sh.hooks.on_status {
            let changed_count = lines.len() != last_lines.len();
            if !ended.is_empty() || changed_count || (last_status.elapsed() >= Duration::from_secs(1) && lines != last_lines) {
                h(&lines);
                last_status = Instant::now();
                last_lines = lines;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_words() {
        assert_eq!(Select::parse("r3"), Select::Id(3));
        assert_eq!(Select::parse("3"), Select::Id(3));
        assert_eq!(Select::parse("all"), Select::All);
        assert_eq!(Select::parse("last"), Select::Last);
        assert_eq!(Select::parse("dino"), Select::Name("dino".into()));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_dur("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_dur("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_dur("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_dur("12"), Some(Duration::from_secs(12)));
        assert_eq!(parse_dur("r2"), None);
    }
}
