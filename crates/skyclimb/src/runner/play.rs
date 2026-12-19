//! The runner player: a native reflex program body that reads every frame of the game canvas and
//! sends Space and Down the way Chrome's game takes them.
//!
//! What it does on each new frame:
//! - speed: how far the ground moved against a picture 50 to 150 ms old (game pixels per 60 Hz
//!   frame; Chrome adds to it on every frame it draws, so on a fast display it climbs faster);
//! - the T-rex's height: the run of inked rows in its columns nearest its height a frame before
//!   (a cactus passing under it or a bird over it is another run);
//! - obstacles ahead, by the height of their lowest part: on the ground (cacti, low birds) is
//!   jumped, a bird at head height is ducked under, a high bird is let pass;
//! - a jump starts when the obstacle (with any close behind it, cleared in the same jump) is in
//!   the middle of the distance window that Chrome's jump clears at this speed and frame rate,
//!   after the frame's age and the measured input delay (`jump_path`). Space goes down only on
//!   the ground 20 ms after landing (on the first frame that shows it down, Chrome often ignores it) and is held to the top (a
//!   release between 30 and 63 pixels up cuts the jump short). Once the obstacle is behind,
//!   Down drops the T-rex fast and is let go low in the air (let go after landing, the game turns
//!   the drop into a duck);
//! - game over (the letters show): the score is read and, with `restart`, Space starts the next
//!   game after the game's guard time.

use super::score::Digits;
use super::{Geo, LOW, Sense, game_over, sense};
use skyclimb_reflex::act::Act;
use skyclimb_reflex::program::{Native, NativeOut};
use skyclimb_reflex::sense::{Scope, Sensors};

/// The T-rex's jump as Chrome computes it, from take-off: on every drawn frame (`dt` ms apart)
/// the height moves by the velocity times dt / (1000/60), rounded to a whole pixel, and gravity
/// adds 0.6 times the same. On a fast display the rounding matters: near the top the move rounds
/// to nothing and the T-rex hangs for 100 ms. The start velocity is 10 + speed / 10; above 63
/// pixels it is cut to 5. The game ends a jump early only on a Space release above 30 pixels
/// (the velocity is then cut to 5 at once), so the player holds Space to the top.
/// Returns (ms after take-off, feet height) per frame until landing.
pub fn jump_path(v: f64, dt: f64) -> Vec<(f64, f64)> {
    let fe = dt / (1000.0 / 60.0);
    let (mut y, mut vy, mut t) = (0.0f64, 10.0 + v / 10.0, 0.0);
    let mut out = Vec::with_capacity(200);
    loop {
        t += dt;
        y += (vy * fe).round();
        vy -= 0.6 * fe;
        if y > 63.0 && vy > 5.0 {
            vy = 5.0;
        }
        if y < 0.0 || out.len() > 2000 {
            return out;
        }
        out.push((t, y));
    }
}

/// When (ms after take-off) the T-rex's feet pass `height` going up and coming down.
pub fn jump_window(v: f64, dt: f64, height: f64) -> Option<(f64, f64)> {
    let p = jump_path(v, dt);
    let up = p.iter().find(|x| x.1 >= height)?.0;
    let down = p.iter().rev().find(|x| x.1 >= height)?.0 + dt;
    Some((up, down))
}

/// The T-rex's collision boxes that matter over an obstacle, from Chrome's: (height of the
/// box's bottom over the feet, front of the box and back of it in pixels behind the T-rex's
/// front). Legs, then the body and tail, then the head.
const PARTS: [(f64, f64, f64); 3] = [(0.0, 20.0, 39.0), (20.0, 13.0, 43.0), (31.0, 5.0, 22.0)];

/// Distances from the T-rex's front (game pixels) at which Space, sent `age` ms before the
/// T-rex can leave the ground (the frame's age plus the input delay), clears an obstacle `width`
/// wide whose top is `height` over the ground, coming at world speed `v` (game pixels per 60 Hz
/// frame) on a display drawing every `dt` ms. Each part of the T-rex must be over the obstacle's
/// top before the obstacle reaches it and stay there until the obstacle has passed it (the
/// game's obstacle boxes are 2 pixels in from the picture on each side).
pub fn jump_span(v: f64, dt: f64, width: f64, height: f64, age: f64) -> Option<(f64, f64)> {
    let speed = v * 0.06;
    let (mut lo, mut hi) = (f64::MIN, f64::MAX);
    for (above, front, back) in PARTS {
        let need = height + 1.0 - above;
        if need <= 0.0 {
            continue;
        }
        let (up, down) = jump_window(v, dt, need)?;
        lo = lo.max(speed * (up + age) - front + 2.0);
        hi = hi.min(speed * (down + age) - (width - 2.0) - back);
    }
    Some((lo, hi))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Jump,
    Duck,
}

/// An obstacle ahead in game pixels: distance from the T-rex's front, width, top over the feet.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ahead {
    d: f64,
    w: f64,
    top: f64,
    kind: Kind,
}

fn ahead(g: &Geo, s: &Sense) -> Vec<Ahead> {
    let low = g.foot - g.px(LOW);
    let front = g.front();
    s.obs
        .iter()
        .filter(|o| o.x1 - o.x0 >= g.px(4.0))
        .filter_map(|o| {
            let bot = g.game(low - o.bot);
            let top = g.game(low - o.top) + LOW;
            // A high bird (or the moon) passes over a running T-rex.
            if bot >= 50.0 {
                return None;
            }
            // Off the ground: a bird at head height (its wings move its top and bottom by ten).
            // Low birds fly on the ground line and are jumped like cacti.
            let kind = if bot > 8.0 { Kind::Duck } else { Kind::Jump };
            Some(Ahead {
                d: g.game(o.x0 - front),
                w: g.game(o.x1 - o.x0),
                top,
                kind,
            })
        })
        .collect()
}

/// One step of a key test.
#[derive(Clone, Copy, Debug)]
enum Step {
    Key(&'static str, bool),
    Wait(u64),
    /// Until the T-rex is back on the ground.
    Ground,
    /// Until it is at least this high, or below this height.
    Lift(f64),
    Below(f64),
}

use Step::{Below, Ground, Key, Lift, Wait};

/// The key tests: each holds what the game is said to do with a sequence.
const PROBES: &[(&str, &[Step])] = &[
    (
        "Space 20 ms after landing",
        &[
            Key("space", true),
            Lift(68.0),
            Key("space", false),
            Ground,
            Wait(20),
            Key("space", true),
            Wait(150),
            Key("space", false),
            Wait(700),
        ],
    ),
    (
        "Down in the air, let go below 30, Space 20 ms after landing",
        &[
            Key("space", true),
            Lift(68.0),
            Key("space", false),
            Key("down", true),
            Below(30.0),
            Key("down", false),
            Ground,
            Wait(20),
            Key("space", true),
            Wait(150),
            Key("space", false),
            Wait(700),
        ],
    ),
];

struct Probe {
    k: usize,
    step: usize,
    since: u64,
    start: u64,
    log: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Over {
    Playing,
    /// Game over seen at this time (store clock).
    Seen(u64),
    /// Space went down for the restart at this time.
    Pressed(u64),
}

pub struct Player {
    pub geo: Geo,
    restart: bool,
    /// Finds the game again (after the start, which can scale the canvas to the window).
    refind: Option<Box<dyn FnMut() -> Option<Geo> + Send>>,
    /// The start: the first frame counter seen and when, and when Space went down for it.
    first_changes: Option<(u64, u64)>,
    start_pressed: Option<u64>,
    /// The store clock, for key times.
    now: Box<dyn Fn() -> u64 + Send>,
    /// Speed (game pixels per 60 Hz frame), from the ground's movement.
    v: f64,
    /// Ground profiles of the last 200 ms (capture time, profile).
    hist: std::collections::VecDeque<(u64, Vec<u16>)>,
    probe: Option<Probe>,
    probe_next: usize,
    probe_file: Option<std::path::PathBuf>,
    changes: u64,
    last_frame_at: u64,
    /// Time between the game's drawn frames (ms), from the captures that changed.
    dt: f64,
    last_cap: u64,
    space_at: Option<u64>,
    /// Down held: for a duck (until this time) or a fast drop.
    duck_until: Option<u64>,
    drop: bool,
    /// The jumped obstacle's far end leaves the T-rex's back at this time.
    clear_at: Option<u64>,
    /// When the T-rex was last seen in the air, and first seen back on the ground.
    air_at: u64,
    landed_at: u64,
    misses: u32,
    /// The T-rex's height in the frame before.
    lift: f64,
    /// Space sent while on the ground: when, for the delay to take-off.
    takeoff_wait: Option<u64>,
    delays: Vec<u64>,
    over: Over,
    game_start: Option<u64>,
    pub scores: Vec<(Option<u32>, f64)>,
    digits: Digits,
    /// A game over whose score is not read yet (since then).
    unread: Option<u64>,
    /// The score of the game under way, read twice a second, and when.
    score_now: Option<u32>,
    score_at: u64,
    jumps: u32,
    ducks: u32,
    frames: u64,
    /// Ends the program at the first game over (without `restart`).
    done: Option<String>,
    /// When the player started (store clock).
    born: u64,
}

impl Player {
    pub fn new(geo: Geo, restart: bool, now: impl Fn() -> u64 + Send + 'static) -> Player {
        let born = now();
        Player {
            born,
            geo,
            restart,
            refind: None,
            first_changes: None,
            start_pressed: None,
            now: Box::new(now),
            v: 6.0,
            hist: std::collections::VecDeque::new(),
            probe: None,
            probe_next: 0,
            probe_file: std::env::var_os("SKYCLIMB_RUNNER_PROBE").map(Into::into),
            changes: u64::MAX,
            last_frame_at: 0,
            dt: 1000.0 / 60.0,
            last_cap: 0,
            space_at: None,
            duck_until: None,
            drop: false,
            clear_at: None,
            air_at: 0,
            landed_at: 0,
            misses: 0,
            lift: 0.0,
            takeoff_wait: None,
            delays: Vec::new(),
            over: Over::Playing,
            game_start: None,
            scores: Vec::new(),
            digits: Digits::default(),
            unread: None,
            score_now: None,
            score_at: 0,
            jumps: 0,
            ducks: 0,
            frames: 0,
            done: None,
        }
    }

    /// Key to take-off on this page: the median measured, 25 ms until five are measured.
    fn delay_ms(&self) -> f64 {
        if self.delays.len() < 5 {
            return 25.0;
        }
        let mut d = self.delays.clone();
        d.sort_unstable();
        d[d.len() / 2] as f64 / 1000.0
    }

    pub fn delay_line(&self) -> Option<String> {
        if self.delays.is_empty() {
            return None;
        }
        let mut d = self.delays.clone();
        d.sort_unstable();
        let q = |f: f64| d[((d.len() - 1) as f64 * f).round() as usize] as f64 / 1000.0;
        Some(format!(
            "key to take-off p50 {:.1} ms, p90 {:.1} ms over {} jumps",
            q(0.5),
            q(0.9),
            d.len()
        ))
    }

    /// The ground's texture per column (ink rows in the band around the feet), ahead of the T-rex.
    fn ground(&self, w: i32, h: i32, px: &[u32], bg: u32) -> Vec<u16> {
        let g = &self.geo;
        let (y0, y1) = ((g.foot - g.px(4.0)).max(0), (g.foot + g.px(6.0)).min(h));
        ((g.rex_x + g.px(62.0)).max(0)..super::canvas_end(g, w, h, px, bg))
            .map(|x| (y0..y1).filter(|&y| super::diff(px[(y * w + x) as usize], bg) > g.tol).count() as u16)
            .collect()
    }

    /// Ground shift between two profiles (pixels moved left), to a tenth of a pixel.
    fn shift(a: &[u16], b: &[u16], min: usize, max: usize) -> Option<f64> {
        let n = a.len().min(b.len());
        if n < max * 3 || min + 1 >= max {
            return None;
        }
        let cost = |k: usize| -> f64 {
            let m = n - k;
            (0..m).map(|i| (a[i + k] as i32 - b[i] as i32).unsigned_abs() as f64).sum::<f64>() / m as f64
        };
        let c: Vec<f64> = (0..=max).map(|k| if k < min { f64::MAX } else { cost(k) }).collect();
        let (k, &best) = c.iter().enumerate().min_by(|x, y| x.1.total_cmp(y.1))?;
        let mean = c[min..].iter().sum::<f64>() / (c.len() - min) as f64;
        if best > 0.6 * mean || k <= min {
            return None;
        }
        if k >= max {
            return Some(k as f64);
        }
        let (l, r) = (c[k - 1], c[k + 1]);
        let den = l - 2.0 * best + r;
        Some(k as f64 + if den > 0.0 { 0.5 * (l - r) / den } else { 0.0 })
    }

    /// One frame. `held`: keys the program holds now (released by a pause, say).
    pub fn frame(&mut self, w: i32, h: i32, px: &[u32], cap: u64, held: &[String], out: &mut NativeOut) {
        let g = self.geo;
        let now = (self.now)();
        let se = sense(&g, w, h, px, self.lift);
        self.lift = if se.rex.is_some() { se.lift } else { self.lift };
        self.frames += 1;
        let space = held.iter().any(|k| k == "space");
        let down = held.iter().any(|k| k == "down");
        if !space {
            self.space_at = None;
        }
        // Space down with no jump of ours under way (a start or restart press): let it go, or
        // the next jump is lost (the game starts a jump only on a fresh press).
        if space && self.space_at.is_none() && self.probe.is_none() && !game_over(&g, &se) {
            out.acts.push(Act::Up("space".into()));
        }
        if !down {
            self.duck_until = None;
            self.drop = false;
        }
        // Game over: keys up, the score, then the restart.
        if game_over(&g, &se) {
            if self.over == Over::Playing {
                self.over = Over::Seen(now);
                let secs = self.game_start.map_or(0.0, |s| cap.saturating_sub(s) as f64 / 1e6);
                self.scores.push((None, secs));
                self.unread = Some(now);
                self.game_start = None;
                self.score_now = None;
                self.hist.clear();
                // The next game starts at speed 6.
                self.v = 6.0;
            }
            // The score, read on the game over frames (the first may still be drawing it), noted
            // when read or after 400 ms.
            if let Some(t0) = self.unread {
                let score = self.digits.read(&g, w, h, px, se.bg);
                if score.is_some() || now > t0 + 400_000 {
                    self.unread = None;
                    let secs = self.scores.last().map_or(0.0, |x| x.1);
                    if let Some(last) = self.scores.last_mut() {
                        last.0 = score;
                    }
                    let shown = score.map_or_else(
                        || format!("unread ({})", self.digits.explain(&g, w, h, px, se.bg)),
                        |s| s.to_string(),
                    );
                    out.notes
                        .push(format!("game {} over: score {shown} after {secs:.1} s", self.scores.len()));
                    if !self.restart {
                        self.done = Some(format!("game over: score {shown} after {secs:.1} s"));
                    }
                }
            }
            if space {
                out.acts.push(Act::Up("space".into()));
            }
            if down {
                out.acts.push(Act::Up("down".into()));
            }
            if let Some(m) = self.done.take() {
                out.wake = Some(m);
            }
            return;
        }
        if self.over != Over::Playing {
            self.over = Over::Playing;
        }
        self.game_start.get_or_insert(cap);
        // The running score, twice a second (for the report when the program ends mid-game).
        if self.digits.known() == 10 && now > self.score_at + 500_000 {
            self.score_at = now;
            if let Some(n) = self.digits.read(&g, w, h, px, se.bg) {
                self.score_now = Some(n);
            }
        }
        if self.digits.known() < 10 {
            self.digits.learn(&g, w, h, px, se.bg);
        }
        // Speed from the ground, against a picture 50 to 150 ms old: the shift is then tens of
        // pixels, so a pixel of rounding (the canvas is scaled by a fraction) matters little.
        let prof = self.ground(w, h, px, se.bg);
        while self.hist.front().is_some_and(|(t, _)| cap.saturating_sub(*t) > 150_000) {
            self.hist.pop_front();
        }
        if let Some((t0, p0)) = self.hist.front()
            && cap.saturating_sub(*t0) >= 50_000
        {
            let dt = (cap - t0) as f64 / 16_667.0;
            let (min, max) = ((g.s * 3.0 * dt) as usize, (g.s * 16.0 * dt).ceil() as usize + 2);
            if let Some(k) = Self::shift(p0, &prof, min, max.min(400)) {
                let v = g.game(1) * k / dt;
                // The game's speed never falls within a game: a reading well under the estimate
                // is a failed match (night mode fading, a bird over the ground band), not news.
                if (3.0..20.0).contains(&v) && v > self.v - 1.0 {
                    self.v += 0.2 * (v - self.v);
                }
            }
        }
        self.hist.push_back((cap, prof));
        if self.last_cap > 0 && cap > self.last_cap {
            let d = (cap - self.last_cap) as f64 / 1000.0;
            if d < 40.0 {
                self.dt += 0.02 * (d - self.dt);
            }
        }
        self.last_cap = cap;
        let v = self.v.clamp(3.0, 20.0);
        // Game pixels a millisecond.
        let speed = v * 0.06;
        let ground = se.on_ground();
        if !ground {
            self.air_at = cap;
        } else if self.landed_at < self.air_at {
            self.landed_at = cap;
        }
        // Delay from Space to take-off.
        if let Some(t) = self.takeoff_wait {
            if se.lift > 1.0 {
                if cap > t {
                    self.delays.push(cap - t);
                    if self.delays.len() > 400 {
                        self.delays.remove(0);
                    }
                }
                self.takeoff_wait = None;
            } else if now > t + 80_000 {
                // The game did not take the press (key to take-off is 25 to 40 ms): let it go,
                // and tap Down, which clears a duck the game may still count after a drop; the
                // next frame may press again.
                self.takeoff_wait = None;
                if ground {
                    self.misses += 1;
                    if space {
                        out.acts.push(Act::Up("space".into()));
                        self.space_at = None;
                    }
                    if !down {
                        out.acts.push(Act::Down("down".into()));
                        out.acts.push(Act::Up("down".into()));
                    }
                }
            }
        }
        // The frame's age when the key goes out, and the T-rex's take-off delay beyond the
        // table's (measured on this page).
        let age = now.saturating_sub(cap) as f64 / 1000.0 + self.delay_ms();
        let dt = self.dt;
        let lat = age;
        let obs = ahead(&g, &se);
        if self.probe_file.is_some() && self.probe_step(now, cap, &se, &obs, held, out) {
            return;
        }
        // The obstacle to jump next, with any that follow close enough to clear in one jump.
        let mut next: Option<(f64, f64, f64, f64)> = None; // d, width, top, trigger distance
        if let Some(first) = obs.iter().find(|o| o.kind == Kind::Jump) {
            let (mut wd, mut top) = (first.w, first.top);
            for o in obs.iter().filter(|o| o.kind == Kind::Jump && o.d > first.d) {
                let (lo, hi) = jump_span(v, dt, o.d + o.w - first.d, top.max(o.top) + LOW, age).unwrap_or((0.0, -1.0));
                if hi >= lo {
                    wd = o.d + o.w - first.d;
                    top = top.max(o.top);
                } else {
                    break;
                }
            }
            if let Some((lo, hi)) = jump_span(v, dt, wd, top + LOW, age) {
                // The middle of the window: the most room both ways (when the window closes, as
                // for a wide group while the world is slow, the least bad point).
                let at = 0.5 * (lo + hi);
                next = Some((first.d, wd, top, at));
            }
        }
        let duck = obs.iter().find(|o| o.kind == Kind::Duck).copied();
        // Space: held until the T-rex is past 63 pixels (a release between 30 and 63 cuts the
        // jump to about 55), let go long before landing. A press the game did not take (no
        // take-off within 150 ms) is let go.
        if let Some(t) = self.space_at
            && (se.lift >= 68.0 || now > t + 330_000 || (ground && now > t + 90_000))
        {
            out.acts.push(Act::Up("space".into()));
            self.space_at = None;
        }
        // Down: a fast drop is let go low in the air. Let go after the landing, the game has
        // already turned the drop into a duck, and that duck can outlast the release, so the
        // next Space does nothing. A duck ends when the bird has passed.
        if down && self.drop && se.lift < 30.0 {
            out.acts.push(Act::Up("down".into()));
            self.drop = false;
        }
        if down
            && let Some(u) = self.duck_until
            && now >= u
        {
            out.acts.push(Act::Up("down".into()));
            self.duck_until = None;
        }
        // Space only on the ground 20 ms after landing: Chrome ignored about half the presses
        // sent on the first frame that showed the T-rex down (it lands one update later), and
        // presses 15, 30, 45 and 60 ms after landing were taken alike. Waiting longer costs the
        // close pairs at top speed.
        let settled = ground && cap >= self.landed_at + 20_000;
        let space_free = self.space_at.is_none() && !space && self.takeoff_wait.is_none_or(|t| now > t + 70_000);
        let mut rule = format!("v {v:.2} age {lat:.0}");
        let trig = next.map(|n| g.front() + g.px(n.3));
        if let Some((d, wd, top, at)) = next {
            rule.push_str(&format!(" next d {d:.0} w {wd:.0} top {top:.0} at {at:.0}"));
            if settled && space_free && d <= at {
                // A duck or a drop still down: up first, or the jump is lost.
                if down && !out.acts.iter().any(|a| matches!(a, Act::Up(k) if k == "down")) {
                    out.acts.push(Act::Up("down".into()));
                }
                self.duck_until = None;
                self.drop = false;
                out.acts.push(Act::Down("space".into()));
                self.space_at = Some(now);
                self.takeoff_wait = Some(now);
                self.jumps += 1;
                // When the far end passes the T-rex's back (40 behind its front), with margin.
                let ms = (d + wd + 46.0) / speed + lat;
                self.clear_at = Some(now + (ms * 1000.0) as u64);
                rule.push_str(" JUMP");
            }
        }
        // In the air with the obstacle behind: drop fast, to be back on the ground early.
        if !ground && !down && !self.drop && se.lift > 8.0 && self.clear_at.is_some_and(|c| now >= c) {
            out.acts.push(Act::Down("down".into()));
            self.drop = true;
            self.clear_at = None;
            rule.push_str(" DROP");
        }
        // A bird at head height: duck when it is close, until it has passed.
        if let Some(b) = duck
            && ground
            && self.space_at.is_none()
            && next.is_none_or(|n| n.0 > b.d + b.w + 30.0)
        {
            let reach = speed * (lat + 60.0) + 30.0;
            if b.d <= reach {
                // Birds fly a little faster or slower than the ground moves.
                let until = now + (((b.d + b.w + 50.0) / (0.85 * speed) + lat) * 1000.0) as u64;
                if !down {
                    out.acts.push(Act::Down("down".into()));
                    self.ducks += 1;
                    rule.push_str(" DUCK");
                }
                self.duck_until = Some(self.duck_until.map_or(until, |u| u.max(until)).min(now + 1_000_000));
            }
        }
        super::rule_note(cap, trig, rule);
    }

    /// Key tests on the real page (`SKYCLIMB_RUNNER_PROBE` names a file): when the way ahead is
    /// clear, one scripted key sequence; every frame's height over the ground and every key go to
    /// the file. True while a test runs (the player then sends nothing else).
    fn probe_step(&mut self, now: u64, cap: u64, se: &Sense, obs: &[Ahead], held: &[String], out: &mut NativeOut) -> bool {
        if self.probe.is_none() {
            let clear = obs.iter().all(|o| o.d > 330.0);
            if !(clear && se.on_ground() && held.is_empty() && self.space_at.is_none()) {
                return false;
            }
            let k = self.probe_next % PROBES.len();
            self.probe_next += 1;
            self.probe = Some(Probe {
                k,
                step: 0,
                since: now,
                start: now,
                log: format!("{} v {:.1}:", PROBES[k].0, self.v),
            });
        }
        let Some(mut p) = self.probe.take() else { return false };
        p.log
            .push_str(&format!(" {}:{:.0}", (cap.saturating_sub(p.start) / 1000) as i64, se.lift));
        let steps = PROBES[p.k].1;
        loop {
            let Some(st) = steps.get(p.step) else {
                if let Some(f) = &self.probe_file {
                    use std::io::Write;
                    if let Ok(mut fh) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
                        let _ = writeln!(fh, "{}", p.log);
                    }
                }
                return true;
            };
            let t = (now.saturating_sub(p.start) / 1000) as i64;
            match *st {
                Step::Key(k, d) => {
                    out.acts.push(if d { Act::Down(k.into()) } else { Act::Up(k.into()) });
                    p.log.push_str(&format!(" [{t} {k} {}]", if d { "down" } else { "up" }));
                }
                Step::Wait(ms) => {
                    if now < p.since + ms * 1000 {
                        break;
                    }
                }
                Step::Lift(v) | Step::Below(v) => {
                    let up = matches!(*st, Step::Lift(_));
                    let reached = if up { se.lift >= v } else { se.lift < v };
                    if !reached && now < p.since + 1_000_000 {
                        break;
                    }
                }
                Step::Ground => {
                    let timeout = now > p.since + 1_500_000;
                    if !(se.on_ground() && now > p.since + 30_000) && !timeout {
                        break;
                    }
                    p.log.push_str(&format!(" [{t} ground]"));
                }
            }
            p.step += 1;
            p.since = now;
        }
        self.probe = Some(p);
        true
    }

    fn idle(&mut self, held: &[String], out: &mut NativeOut) {
        let now = (self.now)();
        // Keys never stay down for long without frames.
        if held.iter().any(|k| k == "space") && self.space_at.is_some_and(|t| now > t + 330_000) {
            out.acts.push(Act::Up("space".into()));
            self.space_at = None;
        }
        match self.over {
            Over::Seen(t) if self.restart && now > t + 1_000_000 => {
                if !held.iter().any(|k| k == "space") {
                    out.acts.push(Act::Down("space".into()));
                }
                self.over = Over::Pressed(now);
            }
            // The game restarts on the key's release.
            Over::Pressed(t) if now > t + 60_000 && held.iter().any(|k| k == "space") => {
                out.acts.push(Act::Up("space".into()));
            }
            Over::Pressed(t) if now > t + 2_500_000 => self.over = Over::Seen(now - 1_000_000),
            Over::Playing if now > self.last_frame_at.max(self.born) + 1_000_000 => {
                // Nothing moves: a game that waits for its first Space.
                if !held.iter().any(|k| k == "space") {
                    out.acts.push(Act::Down("space".into()));
                    self.over = Over::Pressed(now);
                }
            }
            _ => {}
        }
    }
}

impl Player {
    /// With `refind`, the player starts a game that is not running itself: a canvas that has not
    /// changed for 400 ms gets Space, and 1.5 s later (after the game's intro, which may scale the
    /// canvas to the window) the game is found again.
    pub fn starting(mut self, refind: impl FnMut() -> Option<Geo> + Send + 'static) -> Player {
        self.refind = Some(Box::new(refind));
        self
    }

    /// The start (see `starting`). True while it is under way.
    fn start(&mut self, px: &[u32], out: &mut NativeOut) -> bool {
        if self.refind.is_none() {
            return false;
        }
        let now = (self.now)();
        if let Some(t) = self.start_pressed {
            if now < t + 1_500_000 {
                return true;
            }
            if let Some(g) = self.refind.as_mut().and_then(|f| f())
                && let Ok(mut x) = crate::reflex_glue::RUNNER_GEO.lock()
            {
                *x = Some(g);
                self.geo = g;
            }
            self.refind = None;
            self.hist.clear();
            self.lift = 0.0;
            return false;
        }
        // The picture itself (a repaint of the same picture also counts as a change).
        let changes = px
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, &p| (h ^ p as u64).wrapping_mul(0x100_0000_01b3));
        let (c0, t0) = *self.first_changes.get_or_insert((changes, now));
        if changes != c0 {
            // The game runs already.
            self.refind = None;
            return false;
        }
        if now > t0 + 400_000 {
            out.acts.push(Act::Down("space".into()));
            out.acts.push(Act::Up("space".into()));
            self.start_pressed = Some(now);
        }
        true
    }
}

impl Native for Player {
    fn tick(&mut self, s: &mut dyn Sensors, _scope: &Scope, held: &[String]) -> NativeOut {
        let mut out = NativeOut::default();
        let c = self.geo.canvas;
        let r = skyclimb_reflex::value::Rect::new(c[0], c[1], c[2], c[3]);
        let f = s.frame(_scope, r);
        if let Some(f) = &f
            && self.start(&f.px, &mut out)
        {
            return out;
        }
        if let Some(f) = f
            && f.changes != self.changes
        {
            self.changes = f.changes;
            self.last_frame_at = (self.now)();
            self.frame(f.w, f.h, &f.px, f.capture_us, held, &mut out);
        }
        self.idle(held, &mut out);
        out
    }

    fn values(&self) -> Vec<(String, String)> {
        let scores: Vec<String> = self
            .scores
            .iter()
            .map(|(s, t)| format!("{} in {t:.0} s", s.map_or("?".to_string(), |s| s.to_string())))
            .collect();
        let mut v = vec![
            ("games".to_string(), scores.join("; ")),
            ("jumps".to_string(), self.jumps.to_string()),
            ("ducks".to_string(), self.ducks.to_string()),
            ("missed presses".to_string(), self.misses.to_string()),
            ("speed".to_string(), format!("{:.1}", self.v)),
            ("score digits".to_string(), self.digits.status()),
            (
                "start".to_string(),
                match (self.start_pressed, self.first_changes) {
                    (Some(_), _) => "pressed Space".to_string(),
                    (None, Some(_)) if self.refind.is_none() => "was running".to_string(),
                    (None, Some(_)) => "waiting".to_string(),
                    (None, None) => "no picture".to_string(),
                },
            ),
            (
                "game under way".to_string(),
                match (self.over, self.score_now) {
                    (Over::Playing, Some(n)) => format!("score {n}"),
                    _ => "none".to_string(),
                },
            ),
        ];
        if let Some(d) = self.delay_line() {
            v.push(("delay".to_string(), d));
        }
        v
    }

    fn status(&self) -> String {
        let best = self.scores.iter().filter_map(|s| s.0).max();
        format!(
            "playing, {} game{} over{}",
            self.scores.len(),
            if self.scores.len() == 1 { "" } else { "s" },
            best.map_or(String::new(), |b| format!(", best {b}"))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_jump_hangs_at_the_top_on_a_fast_display() {
        // As measured on Chrome at 240 frames a second: about 85 high, 110 ms at the top, down
        // after 540 ms.
        let p = jump_path(6.0, 1000.0 / 240.0);
        let top = p.iter().map(|x| x.1).fold(0.0, f64::max);
        assert!((83.0..=87.0).contains(&top), "{top}");
        let hang = p.iter().filter(|x| x.1 == top).count() as f64 * 1000.0 / 240.0;
        assert!(hang > 80.0, "{hang}");
        let land = p.last().unwrap().0;
        assert!((520.0..570.0).contains(&land), "{land}");
    }

    #[test]
    fn a_jump_clears_a_wide_group_at_every_speed() {
        // Two large cacti (50 wide) while the world moves slowest; three (75) at full speed.
        for (v, w) in [(4.0, 50.0), (8.0, 75.0), (13.0, 75.0)] {
            for dt in [1000.0 / 60.0, 1000.0 / 240.0] {
                let (lo, hi) = jump_span(v, dt, w, 50.0, 35.0).unwrap();
                assert!(hi > lo, "{v} {dt}: {lo} {hi}");
            }
        }
    }

    #[test]
    fn the_ground_shift_is_found_to_a_fraction() {
        let a: Vec<u16> = (0..400).map(|i| ((i * 37 % 11) as u16) % 3).collect();
        let b: Vec<u16> = a[7..].to_vec();
        let k = Player::shift(&a, &b, 2, 20).unwrap();
        assert!((k - 7.0).abs() < 0.3, "{k}");
    }
}
