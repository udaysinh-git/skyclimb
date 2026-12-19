//! Wall-clock latency of the real runtime thread: a synthetic scene feed flips a button to enabled,
//! and a recording actuator notes when the click leaves. Nothing is injected.

use crate::act::{Act, ActError, Actuator};
use crate::program::Limits;
use crate::runtime::{Hooks, Runtime};
use crate::sense::{Caps, Element, Scene, SceneFeed, Scope, Window};
use crate::value::{Frame, Rect};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
struct Rec(Arc<Mutex<Vec<Instant>>>);

impl Actuator for Rec {
    fn act(&mut self, _s: &Scope, a: &Act) -> Result<(), ActError> {
        if matches!(a, Act::Click { .. }) {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).push(Instant::now());
        }
        Ok(())
    }
}

fn scene(enabled: bool) -> Scene {
    Scene {
        caps: Caps::ALL,
        windows: vec![Window {
            key: 1,
            pid: 1,
            title: "bench".into(),
            rect: Rect::new(0, 0, 800, 600),
            own: false,
            front: true,
        }],
        elements: vec![Element {
            win: 1,
            r: 3,
            role: "button".into(),
            name: "Go".into(),
            rect: Rect::new(100, 100, 80, 30),
            enabled,
            ..Element::default()
        }],
        ..Scene::default()
    }
}

/// `n` trials. With `poke`, the feed wakes the runtime on each change (event-driven); without,
/// the runtime finds the change on its next tick. Returns microseconds per trial.
pub fn thread_latency(n: usize, poke: bool, tick_hz: u32) -> Vec<u64> {
    let feed = SceneFeed::new(scene(false));
    let rec = Rec::default();
    let rt = Runtime::start(
        Limits {
            tick_hz,
            ..Limits::default()
        },
        Box::new(feed.sensors()),
        Box::new(rec.clone()),
        None,
        Hooks::default(),
    );
    let program = "program bench for 10m rate 100\nwhen enabled(button 'Go') do click button 'Go' every 1ms";
    if rt.arm(program, Scope::window(1, "w1", Frame::default())).is_err() {
        return Vec::new();
    }
    let poker = rt.poke_handle();
    let mut out = Vec::with_capacity(n);
    let mut seed = 0x1234_5678u64;
    for _ in 0..n {
        let before = rec.0.lock().map(|v| v.len()).unwrap_or(0);
        let t0 = Instant::now();
        feed.publish(scene(true));
        if poke {
            poker.poke();
        }
        let deadline = t0 + Duration::from_millis(200);
        loop {
            let got = rec.0.lock().ok().and_then(|v| v.get(before).copied());
            if let Some(at) = got {
                out.push(at.duration_since(t0).as_micros() as u64);
                break;
            }
            if Instant::now() > deadline {
                break;
            }
            std::thread::yield_now();
        }
        feed.publish(scene(false));
        if poke {
            poker.poke();
        }
        // A random gap so changes land at random points of the tick.
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        std::thread::sleep(Duration::from_micros(4_000 + seed % 17_000));
    }
    out
}
