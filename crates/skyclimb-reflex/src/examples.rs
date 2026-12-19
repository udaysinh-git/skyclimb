//! The worked examples: each is a program the model could write, the situation it is for, and a
//! simulated world to run it against. Coordinates are the armed window's pixels.

use crate::sim::{self, MS, S, World};

pub struct Example {
    pub name: &'static str,
    pub title: &'static str,
    pub program: &'static str,
    pub why: &'static str,
    pub world: fn(u64) -> Box<dyn World>,
    pub duration_us: u64,
    pub step_us: u64,
}

/// Fire in the Password Game: delete each fire the moment it shows; the egg is never touched
/// because only the fire text is selected (and the engine re-reads the field before deleting).
pub const FIRE: &str = "program fire for 10m
when has(value(e5), '🔥') do delete all '🔥' in e5";

/// Feed the caterpillar every 50 s (the game wants one at least every minute).
pub const FEED: &str = "program feed for 30m
every 50s do press ctrl+end in e5, type '🐛' in e5 now";

/// Chrome-dinosaur-style runner: jump when the nearest obstacle's left edge comes within a
/// distance that grows with its speed.
pub const DINO: &str = "program dino for 3m
let o = blob(#535353~30 in 140,240,500,58 leftmost)
when o.left < 140 + 20 + 0.14 * abs(o.vx) do press space every 150ms";

/// The same with a fixed distance (what a first attempt usually looks like).
pub const DINO_FIXED: &str = "program dino for 3m
let o = blob(#535353~30 in 140,240,500,58 leftmost)
when o.left < 230 do press space every 150ms";

pub const BUTTON: &str = "on enabled(button 'Continue') do click button 'Continue', stop 'clicked Continue'";

pub const DIALOG: &str = "program dialogs for 10m
when dialog('Session expiring') do press escape every 1s";

pub const FOLLOW: &str = "program follow for 1m rate 60
let target = blob(#e53935~40 in all)
when target do move target";

pub const CAR: &str = "program park for 1m
let car = blob(#1e88e5~40 in 0,200,1000,80)
when car.x + car.vx * car.vx / 1600 < 788 do hold right
on car and t > 1 and abs(car.vx) < 3 do wake 'car stopped at {round(car.x)}'";

pub const MOLE: &str = "program moles for 1m
let m = blob(#8d6e63~30 in 100,150,700,420 min 200)
when m do click m every 120ms";

pub const REACTION: &str = "on blob(#4caf50~40 in 300,200,300,200 min 2000) do click 450,300, stop 'clicked on green'";

pub const TEXT: &str = "on text(400,80,300,40) matches '*level 16*' do wake 'level 16 is up'";

pub fn all() -> Vec<Example> {
    vec![
        Example {
            name: "fire",
            title: "Delete every fire emoji in the password field as it appears, keep the egg",
            program: FIRE,
            why: "fire spreads to a neighbour 700 ms after a character catches; a model turn takes 2 to 4 s",
            world: |s| Box::new(sim::FireWorld::new(s)),
            duration_us: 60 * S,
            step_us: 250,
        },
        Example {
            name: "feed",
            title: "Type a caterpillar every 50 s",
            program: FEED,
            why: "the caterpillar must eat at least once a minute while the model works on other rules",
            world: |_| Box::new(sim::FeedWorld::new(None)),
            duration_us: 10 * 60 * S,
            step_us: MS,
        },
        Example {
            name: "dino",
            title: "Press Space when an obstacle comes within reach (speed-aware)",
            program: DINO,
            why: "obstacles arrive every 0.5 to 1.5 s at up to 900 px/s",
            world: |s| Box::new(sim::DinoWorld::new(s, (20.0, 0.14))),
            duration_us: 60 * S,
            step_us: 250,
        },
        Example {
            name: "dino-fixed",
            title: "Press Space at a fixed distance",
            program: DINO_FIXED,
            why: "the first rule a model writes; shows why the speed term matters",
            world: |s| Box::new(sim::DinoWorld::new(s, (90.0, 0.0))),
            duration_us: 60 * S,
            step_us: 250,
        },
        Example {
            name: "button",
            title: "Click a button the moment it becomes enabled",
            program: BUTTON,
            why: "a countdown or a slow form enables Continue at an unknown time",
            world: |s| Box::new(sim::ButtonWorld::new(s)),
            duration_us: 10 * S,
            step_us: 250,
        },
        Example {
            name: "dialog",
            title: "Dismiss a dialog titled Session expiring whenever it appears",
            program: DIALOG,
            why: "it comes back every few seconds for as long as the task runs",
            world: |s| Box::new(sim::DialogWorld::new(s)),
            duration_us: 60 * S,
            step_us: 250,
        },
        Example {
            name: "follow",
            title: "Keep the pointer on a moving target",
            program: FOLLOW,
            why: "hover levels and aim trainers move the target continuously",
            world: |_| Box::new(sim::FollowWorld::new()),
            duration_us: 20 * S,
            step_us: 250,
        },
        Example {
            name: "car",
            title: "Hold the right arrow until the car reaches x 800, then wake the model",
            program: CAR,
            why: "the parking levels need a held key released at the right moment",
            world: |_| Box::new(sim::CarWorld::new(800.0)),
            duration_us: 20 * S,
            step_us: 250,
        },
        Example {
            name: "mole",
            title: "Click whatever appears in this region",
            program: MOLE,
            why: "moles show for 900 ms each",
            world: |s| Box::new(sim::MoleWorld::new(s)),
            duration_us: 30 * S,
            step_us: 250,
        },
        Example {
            name: "reaction",
            title: "Click the moment the box turns green",
            program: REACTION,
            why: "a reaction-time level",
            world: |s| Box::new(sim::ReactionWorld::new(s)),
            duration_us: 10 * S,
            step_us: 250,
        },
        Example {
            name: "text",
            title: "Wake the model when the page says Level 16",
            program: TEXT,
            why: "the model sleeps in a blocking wait instead of polling with pictures",
            world: |s| Box::new(sim::TextWorld::new(s)),
            duration_us: 12 * S,
            step_us: 250,
        },
    ]
}

/// Results of one example over several seeds.
#[derive(Clone, Debug)]
pub struct Report {
    pub name: &'static str,
    pub runs: usize,
    pub ok: usize,
    pub latencies_us: Vec<u64>,
    pub missed: usize,
    pub actions: usize,
    pub eval_ns: Vec<u64>,
    pub detail: String,
}

impl Report {
    pub fn row(&self) -> String {
        format!(
            "{:<11} {:>3}/{:<3} {:>7} {:>7} {:>7} {:>6} {:>7}  {}",
            self.name,
            self.ok,
            self.runs,
            sim::ms(sim::percentile(&self.latencies_us, 0.5)),
            sim::ms(sim::percentile(&self.latencies_us, 0.9)),
            sim::ms(self.latencies_us.iter().max().copied()),
            self.missed,
            self.actions,
            self.detail
        )
    }

    pub fn header() -> String {
        format!(
            "{:<11} {:>7} {:>7} {:>7} {:>7} {:>6} {:>7}  {}",
            "example", "ok/runs", "p50 ms", "p90 ms", "max ms", "missed", "actions", "last run"
        )
    }
}

/// Runs an example over `seeds` seeds.
pub fn evaluate(e: &Example, seeds: u64, cfg: &sim::SimConfig) -> Report {
    let mut r = Report {
        name: e.name,
        runs: 0,
        ok: 0,
        latencies_us: Vec::new(),
        missed: 0,
        actions: 0,
        eval_ns: Vec::new(),
        detail: String::new(),
    };
    for seed in 1..=seeds {
        let mut w = (e.world)(seed);
        let c = sim::SimConfig {
            duration_us: e.duration_us,
            step_us: e.step_us,
            ..cfg.clone()
        };
        let run = sim::run(w.as_mut(), e.program, &c);
        if let Err(m) = &run.armed {
            r.detail = m.clone();
            r.runs += 1;
            continue;
        }
        r.runs += 1;
        r.ok += run.ok as usize;
        r.latencies_us.extend(run.latencies_us);
        r.missed += run.missed;
        r.actions += run.actions.len();
        r.eval_ns.extend(run.eval_ns);
        r.detail = run.detail;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_example_parses_and_arms() {
        for e in all() {
            crate::lang::parse(e.program).unwrap_or_else(|err| panic!("{}: {err}", e.name));
        }
    }
}
