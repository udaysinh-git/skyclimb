//! Runtime tests: timing, cooldowns, rate caps, scope, pauses, STOP, limits, safety, reports.

use crate::act::{Act, ActError, Actuator};
use crate::program::{End, Limits, UserPolicy};
use crate::runtime::{Core, Hooks, Runtime, Select};
use crate::sense::{Caps, Element, Scene, SceneFeed, SceneSensors, Scope, Sprite, Window};
use crate::value::{Frame, Rect};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MS: u64 = 1000;

#[derive(Clone, Default)]
struct Rec {
    log: Arc<Mutex<Vec<(u64, Act)>>>,
    now: Arc<Mutex<u64>>,
    /// Answer every action with this error.
    fail: Arc<Mutex<Option<ActError>>>,
}

impl Rec {
    fn acts(&self) -> Vec<Act> {
        self.log.lock().unwrap().iter().map(|(_, a)| a.clone()).collect()
    }
    fn count(&self, f: impl Fn(&Act) -> bool) -> usize {
        self.acts().iter().filter(|a| f(a)).count()
    }
}

impl Actuator for Rec {
    fn act(&mut self, _s: &Scope, a: &Act) -> Result<(), ActError> {
        if let Some(e) = self.fail.lock().unwrap().clone()
            && !matches!(a, Act::Up(_))
        {
            return Err(e);
        }
        let t = *self.now.lock().unwrap();
        self.log.lock().unwrap().push((t, a.clone()));
        Ok(())
    }
}

fn win(front: bool, own: bool) -> Window {
    Window {
        key: 1,
        pid: 5,
        title: "Game".into(),
        rect: Rect::new(0, 0, 800, 600),
        own,
        front,
    }
}

fn scene() -> Scene {
    Scene {
        caps: Caps::ALL,
        windows: vec![win(true, false)],
        elements: vec![Element {
            win: 1,
            r: 5,
            role: "edit".into(),
            name: "Password".into(),
            value: Some("abc".into()),
            rect: Rect::new(10, 10, 300, 30),
            enabled: true,
            focused: true,
            ..Element::default()
        }],
        ..Scene::default()
    }
}

fn scope() -> Scope {
    Scope::window(1, "w1", Frame::default())
}

/// A core, sensors over a scene, and a recorder; `step` runs ticks at 60 Hz.
struct Rig {
    core: Core,
    s: SceneSensors,
    rec: Rec,
    t: u64,
}

impl Rig {
    fn new(sc: Scene) -> Rig {
        Rig::with(sc, Limits::default())
    }
    fn with(sc: Scene, limits: Limits) -> Rig {
        Rig {
            core: Core::new(limits),
            s: SceneSensors::new(Arc::new(sc)),
            rec: Rec::default(),
            t: 0,
        }
    }
    fn arm(&mut self, src: &str) -> Result<u32, String> {
        let t = self.t;
        self.core.arm(src, scope(), t, &mut self.s).map(|a| a.id)
    }
    fn set(&mut self, f: impl FnOnce(&mut Scene)) {
        let mut sc = (*self.s.scene).clone();
        f(&mut sc);
        sc.frame_us = self.t;
        self.s.set(Arc::new(sc));
    }
    /// Ticks at 60 Hz until `until_ms`; returns what ended.
    fn run_to(&mut self, until_ms: u64) -> Vec<crate::program::Summary> {
        let mut ended = Vec::new();
        while self.t < until_ms * MS {
            self.t += 16_667;
            *self.rec.now.lock().unwrap() = self.t;
            let t = self.t;
            let mut sc = (*self.s.scene).clone();
            sc.frame_us = t;
            self.s.set(Arc::new(sc));
            ended.extend(self.core.tick(t, &mut self.s, &mut self.rec));
        }
        ended
    }
}

#[test]
fn timer_fires_on_schedule_and_now_fires_at_arm() {
    let mut r = Rig::new(scene());
    r.arm("every 1s do press a").unwrap();
    r.run_to(3500);
    let times: Vec<u64> = r.rec.log.lock().unwrap().iter().map(|(t, _)| *t / MS).collect();
    assert_eq!(times.len(), 3, "{times:?}");
    for (k, t) in times.iter().enumerate() {
        let want = (k as u64 + 1) * 1000;
        assert!(*t >= want && *t < want + 17, "{times:?}");
    }
    let mut r = Rig::new(scene());
    r.arm("every 1s do press a now").unwrap();
    r.run_to(1500);
    assert_eq!(r.rec.acts().len(), 2);
}

#[test]
fn when_rule_cooldown_and_on_rule_edges() {
    // `when` with every 200ms: 5 fires per second while true.
    let mut r = Rig::new(scene());
    r.arm("when exists(e5) do press a every 200ms").unwrap();
    r.run_to(1000);
    let n = r.rec.acts().len();
    assert!((5..=6).contains(&n), "{n}");
    // The default cooldown (150 ms) applies without `every`.
    let mut r = Rig::new(scene());
    r.arm("when exists(e5) do press a").unwrap();
    r.run_to(1000);
    let n = r.rec.acts().len();
    assert!((6..=7).contains(&n), "{n}");
    // `on` fires once per rising edge.
    let mut r = Rig::new(scene());
    r.arm("on enabled(e5) do press a").unwrap();
    r.run_to(500);
    assert_eq!(r.rec.acts().len(), 1);
    r.set(|s| s.elements[0].enabled = false);
    r.run_to(600);
    r.set(|s| s.elements[0].enabled = true);
    r.run_to(900);
    assert_eq!(r.rec.acts().len(), 2);
}

#[test]
fn rate_cap_holds_actions_back() {
    // Three rules that want 60 actions a second each; the cap lets 20 through per second.
    let mut r = Rig::new(scene());
    r.arm("program flood rate 20\nwhen exists(e5) do press a every 10ms\nwhen exists(e5) do press b every 10ms\nwhen exists(e5) do press c every 10ms")
        .unwrap();
    r.run_to(2000);
    let log = r.rec.log.lock().unwrap().clone();
    for w in 0..2u64 {
        let n = log.iter().filter(|(t, _)| *t >= w * 1_000_000 && *t < (w + 1) * 1_000_000).count();
        assert!(n <= 21, "second {w}: {n}");
        assert!(n >= 15, "second {w}: {n}");
    }
    let ended = r.core.cancel(&Select::All, "test", r.t, &mut r.rec);
    assert!(ended[0].stats.capped > 50, "{:?}", ended[0].stats);
    assert!(ended[0].line().contains("held back by the rate cap"));
}

#[test]
fn rate_above_the_maximum_is_refused() {
    let mut r = Rig::new(scene());
    let e = r.arm("program x rate 500\nwhen exists(e5) do press a").unwrap_err();
    assert!(e.contains("at most 100"), "{e}");
    let e = r.arm("program x for 2h\nwhen exists(e5) do press a").unwrap_err();
    assert!(e.contains("at most 60 min"), "{e}");
}

#[test]
fn lifetime_default_and_custom() {
    let mut r = Rig::new(scene());
    r.arm("every 10s do press a").unwrap();
    let ended = r.run_to(5 * 60 * 1000 + 100);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].end, End::Timeout);
    assert!((ended[0].ran_us as i64 - 300_000_000).abs() < 20_000);
    let mut r = Rig::new(scene());
    r.arm("program short for 2s\nevery 10s do press a").unwrap();
    let ended = r.run_to(2100);
    assert_eq!(ended[0].end, End::Timeout);
}

#[test]
fn max_programs_and_rules() {
    let mut r = Rig::with(
        scene(),
        Limits {
            max_programs: 2,
            max_rules: 2,
            ..Limits::default()
        },
    );
    r.arm("every 1s do press a").unwrap();
    r.arm("every 1s do press a").unwrap();
    let e = r.arm("every 1s do press a").unwrap_err();
    assert!(e.contains("2 programs already run"), "{e}");
    let mut r = Rig::with(
        scene(),
        Limits {
            max_rules: 2,
            ..Limits::default()
        },
    );
    let e = r.arm("every 1s do press a; every 1s do press b; every 1s do press c").unwrap_err();
    assert!(e.contains("at most 2"), "{e}");
}

#[test]
fn pauses_when_not_in_front_and_resumes() {
    let mut r = Rig::new(scene());
    r.arm("when exists(e5) do press a every 100ms").unwrap();
    r.run_to(500);
    let before = r.rec.acts().len();
    r.set(|s| s.windows[0].front = false);
    r.run_to(1500);
    assert_eq!(r.rec.acts().len(), before, "no input while another window is in front");
    assert!(r.core.status(r.t)[0].contains("not in front"));
    r.set(|s| s.windows[0].front = true);
    r.run_to(2000);
    assert!(r.rec.acts().len() > before);
    let s = r.core.cancel(&Select::All, "t", r.t, &mut r.rec);
    assert!(s[0].stats.paused_front_us >= 900_000, "{:?}", s[0].stats);
}

#[test]
fn a_program_that_only_watches_runs_in_the_background() {
    // No input actions: it keeps watching while the window is behind another.
    let mut r = Rig::new(scene());
    r.arm("on value(e5) == 'abcd' do wake 'changed'").unwrap();
    r.set(|s| s.windows[0].front = false);
    r.run_to(300);
    r.set(|s| s.elements[0].value = Some("abcd".into()));
    let ended = r.run_to(400);
    assert_eq!(ended[0].end, End::Woke("changed".into()));
}

#[test]
fn user_input_pauses_then_resumes_after_quiet() {
    let mut r = Rig::new(scene());
    r.arm("program p quiet 1s\nwhen exists(e5) do press a every 100ms").unwrap();
    r.run_to(500);
    let before = r.rec.acts().len();
    // The user types from 0.5 s to 1.5 s.
    for k in 0..60 {
        let at = 500 * MS + k * 16_667;
        r.set(|s| s.user_input_us = Some(at));
        r.run_to(500 + (k + 1) * 17);
    }
    let during = r.rec.acts().len();
    assert!(during - before <= 1, "{before} {during}");
    // Quiet for 1 s after the last input, then it goes on.
    r.run_to(2200);
    assert_eq!(r.rec.acts().len(), during, "still within the quiet time");
    r.run_to(3500);
    assert!(r.rec.acts().len() > during);
}

#[test]
fn user_input_can_cancel_instead() {
    let mut r = Rig::with(
        scene(),
        Limits {
            on_user_input: UserPolicy::Cancel,
            ..Limits::default()
        },
    );
    r.arm("when exists(e5) do press a every 100ms").unwrap();
    r.run_to(300);
    let t = r.t;
    r.set(|s| s.user_input_us = Some(t));
    let ended = r.run_to(400);
    assert_eq!(ended[0].end, End::Cancelled("the user took over".into()));
}

#[test]
fn hold_releases_when_the_condition_ends_and_on_pause() {
    let mut sc = scene();
    sc.sprites.push(Sprite {
        color: 0x1E88E5,
        rect: Rect::new(100, 200, 40, 20),
        vel: (0.0, 0.0),
    });
    let mut r = Rig::new(sc);
    r.arm("let car = blob(#1e88e5 in all)\nwhen car.x < 400 do hold right").unwrap();
    r.run_to(500);
    assert_eq!(r.rec.acts(), vec![Act::Down("right".into())]);
    r.set(|s| s.sprites[0].rect.x = 500);
    r.run_to(600);
    assert_eq!(r.rec.acts().last(), Some(&Act::Up("right".into())));
    // Held again, then the user takes the keyboard: released at once.
    r.set(|s| s.sprites[0].rect.x = 100);
    r.run_to(700);
    assert_eq!(r.rec.acts().last(), Some(&Act::Down("right".into())));
    let t = r.t;
    r.set(|s| s.user_input_us = Some(t));
    r.run_to(800);
    assert_eq!(r.rec.acts().last(), Some(&Act::Up("right".into())));
}

#[test]
fn ending_releases_keys_put_down() {
    let mut r = Rig::new(scene());
    r.arm("program k for 1s\nafter 100ms do down shift").unwrap();
    // `after` retires itself; the program is done and lets go of shift.
    let ended = r.run_to(300);
    assert_eq!(ended[0].end, End::Done(None));
    assert_eq!(r.rec.acts(), vec![Act::Down("shift".into()), Act::Up("shift".into())]);
    let mut r = Rig::new(scene());
    r.arm("on exists(e5) do hold space for 500ms").unwrap();
    r.run_to(100);
    let ended = r.core.cancel(&Select::All, "x", r.t, &mut r.rec);
    assert_eq!(ended.len(), 1);
    assert_eq!(r.rec.acts(), vec![Act::Down("space".into()), Act::Up("space".into())]);
}

#[test]
fn stop_from_the_actuator_ends_the_program() {
    let mut r = Rig::new(scene());
    r.arm("when exists(e5) do press a every 100ms").unwrap();
    r.run_to(200);
    *r.rec.fail.lock().unwrap() = Some(ActError::Stopped);
    let ended = r.run_to(400);
    assert_eq!(ended[0].end, End::Stopped);
    assert!(ended[0].line().contains("STOPPED by the user"));
}

#[test]
fn repeated_refusals_end_with_a_message() {
    let mut r = Rig::new(scene());
    r.arm("when exists(e5) do press a every 50ms").unwrap();
    *r.rec.fail.lock().unwrap() = Some(ActError::Refused("blocked".into()));
    let ended = r.run_to(1000);
    match &ended[0].end {
        End::Error(m) => assert!(m.contains("refused 5 times in a row: blocked"), "{m}"),
        e => panic!("{e:?}"),
    }
}

#[test]
fn a_rule_without_effect_ends_its_program() {
    // The press does nothing to e5: after 20 fires on the same value the program stops.
    let mut r = Rig::new(scene());
    r.arm("when has(value(e5), 'abc') do press delete in e5").unwrap();
    let ended = r.run_to(10_000);
    match &ended[0].end {
        End::Error(m) => assert!(m.contains("no effect"), "{m}"),
        e => panic!("{e:?}"),
    }
    assert!(ended[0].ran_us < 4_000_000);
    // When the value changes between fires, it keeps going.
    let mut r = Rig::new(scene());
    r.arm("program p for 5s\nwhen has(value(e5), 'abc') do press delete in e5").unwrap();
    for k in 0..30 {
        r.set(|s| s.elements[0].value = Some(format!("abc{k}")));
        r.run_to((k + 1) * 160);
    }
    assert!(r.core.running() == 1);
}

#[test]
fn never_types_into_password_fields() {
    let mut sc = scene();
    sc.elements[0].password = true;
    let mut r = Rig::new(sc);
    let e = r.arm("every 1s do type 'x' in e5").unwrap_err();
    assert!(e.contains("password field"), "{e}");
    // A field that turns into a password field later ends the program before typing.
    let mut r = Rig::new(scene());
    r.arm("every 100ms do type 'x' in e5").unwrap();
    r.set(|s| s.elements[0].password = true);
    let ended = r.run_to(500);
    assert!(matches!(&ended[0].end, End::Error(m) if m.contains("password")));
    assert!(r.rec.acts().is_empty());
    // And never reads one: value() is nothing.
    let mut sc = scene();
    sc.elements[0].password = true;
    let mut r = Rig::new(sc);
    r.arm("on t > 0.1 do wake 'v={value(e5)} t={text(e5)}'").unwrap();
    let ended = r.run_to(300);
    assert_eq!(ended[0].end, End::Woke("v=none t=none".into()));
}

#[test]
fn never_acts_on_own_windows_and_stays_in_scope() {
    let mut sc = scene();
    sc.windows[0].own = true;
    let mut r = Rig::new(sc);
    let e = r.arm("every 1s do press a").unwrap_err();
    assert!(e.contains("skyclimb's own"), "{e}");
    // Clicks outside the window (or the program's region) are refused, not sent.
    let mut r = Rig::new(scene());
    r.arm("program p in 0,0,200,200\nevery 100ms do click 300,300").unwrap();
    let ended = r.run_to(500);
    assert!(matches!(&ended[0].end, End::Error(m) if m.contains("outside w1")), "{:?}", ended);
    assert!(r.rec.acts().is_empty());
}

#[test]
fn window_closing_ends_the_program() {
    let mut r = Rig::new(scene());
    r.arm("every 1s do press a").unwrap();
    r.run_to(100);
    r.set(|s| s.windows.clear());
    let ended = r.run_to(200);
    assert_eq!(ended[0].end, End::Cancelled("w1 closed".into()));
}

#[test]
fn coordinates_follow_the_frame() {
    // A picture at half scale with its origin at 100,50: picture point 10,20 is screen 120,90.
    let mut core = Core::new(Limits::default());
    let mut s = SceneSensors::new(Arc::new(scene()));
    let mut rec = Rec::default();
    let sc = Scope::window(
        1,
        "c2",
        Frame {
            origin: (100, 50),
            scale: 2.0,
        },
    );
    core.arm("on t >= 0 do click 10,20", sc, 0, &mut s).unwrap();
    core.tick(16_667, &mut s, &mut rec);
    assert_eq!(
        rec.acts(),
        vec![Act::Click {
            at: (120, 90),
            button: crate::lang::Btn::Left,
            count: 1
        }]
    );
}

#[test]
fn fire_rule_deletes_from_the_end_and_keeps_the_egg() {
    let mut sc = scene();
    sc.elements[0].value = Some("a🔥b🥚🔥".into());
    let mut r = Rig::new(sc);
    r.arm("when has(value(e5), '🔥') do delete all '🔥' in e5").unwrap();
    r.run_to(20);
    let acts = r.rec.acts();
    let carets: Vec<usize> = acts
        .iter()
        .filter_map(|a| if let Act::Caret { index, .. } = a { Some(*index) } else { None })
        .collect();
    assert_eq!(carets, vec![4, 1], "last first, so the first index stays right");
    assert_eq!(r.rec.count(|a| matches!(a, Act::Press { chord, .. } if chord == "delete")), 2);
}

#[test]
fn wake_note_vars_and_report() {
    let mut r = Rig::new(scene());
    r.arm("var n = 0\nevery 100ms do set n = n + 1, note 'n is {n}' max 3\non n >= 3 do wake 'counted {n}'")
        .unwrap();
    let ended = r.run_to(1000);
    assert_eq!(ended[0].end, End::Woke("counted 3".into()));
    let line = ended[0].line();
    assert!(line.contains("woke: counted 3") && line.contains("n=3"), "{line}");
    assert!(line.contains("rule 1 fired 3x"), "{line}");
}

#[test]
fn wait_action_delays_the_rest() {
    let mut r = Rig::new(scene());
    r.arm("on exists(e5) do press a, wait 300ms, press b once").unwrap();
    let ended = r.run_to(1000);
    let log = r.rec.log.lock().unwrap().clone();
    assert_eq!(log.len(), 2);
    let gap = log[1].0 - log[0].0;
    assert!((300_000..320_000).contains(&gap), "{gap}");
    assert_eq!(ended[0].end, End::Done(None));
}

#[test]
fn reports_come_once() {
    let mut r = Rig::new(scene());
    r.arm("after 50ms do stop 'ok'").unwrap();
    r.run_to(100);
    let v = r.core.take_reports();
    assert_eq!(v.len(), 1);
    assert!(r.core.take_reports().is_empty());
}

#[test]
fn missing_sensors_are_named_at_arm() {
    let mut sc = scene();
    sc.caps.pixels = false;
    let mut r = Rig::new(sc);
    let e = r.arm("let o = blob(#ff0000 in all); when o do click o").unwrap_err();
    assert!(e.contains("no pixel sensor"), "{e}");
}

#[test]
fn blob_velocity_is_tracked_between_frames() {
    let mut sc = scene();
    sc.sprites.push(Sprite {
        color: 0x535353,
        rect: Rect::new(700, 250, 20, 40),
        vel: (0.0, 0.0),
    });
    let mut r = Rig::new(sc);
    r.arm("let o = blob(#535353 in all)\non o.vx < -400 do wake 'fast {round(o.vx)}'")
        .unwrap();
    // 600 px/s to the left: 10 px per 16.7 ms frame.
    let mut ended = Vec::new();
    for k in 0..30 {
        r.set(|s| s.sprites[0].rect.x = 700 - (k * 10));
        ended.extend(r.run_to((k as u64 + 1) * 17));
        if !ended.is_empty() {
            break;
        }
    }
    match &ended[0].end {
        End::Woke(m) => {
            let v: f64 = m.trim_start_matches("fast ").parse().unwrap();
            assert!((-650.0..=-550.0).contains(&v), "{m}");
        }
        e => panic!("{e:?}"),
    }
}

// ------------------------------------------------------------------------------------------------
// The thread

fn thread_rt(feed: &SceneFeed, rec: &Rec, stop: Option<skyclimb_input::StopSignal>) -> Runtime {
    Runtime::start(
        Limits::default(),
        Box::new(feed.sensors()),
        Box::new(rec.clone()),
        stop,
        Hooks::default(),
    )
}

#[test]
fn thread_stop_signal_cancels_everything_within_a_tick() {
    let feed = SceneFeed::new(scene());
    let rec = Rec::default();
    let stop = skyclimb_input::StopSignal::new();
    let rt = thread_rt(&feed, &rec, Some(stop.clone()));
    rt.arm("every 10s do press a", scope()).unwrap();
    rt.arm("when exists(e5) do hold right", scope()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(rt.running(), 2);
    let t0 = std::time::Instant::now();
    stop.trip(skyclimb_input::StopSource::Hotkey("ctrl+alt+backspace".into()));
    while rt.running() > 0 && t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rt.running(), 0);
    assert!(t0.elapsed() < Duration::from_millis(100), "{:?}", t0.elapsed());
    let reports = rt.take_reports();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|r| r.contains("STOPPED")));
    // The held key was let go.
    assert_eq!(rec.acts().last(), Some(&Act::Up("right".into())));
}

#[test]
fn thread_wait_blocks_until_the_end_and_consumes_the_report() {
    let feed = SceneFeed::new(scene());
    let rec = Rec::default();
    let rt = thread_rt(&feed, &rec, None);
    let line = rt.command("on value(e5) == 'go' do wake 'saw go'", || Ok(scope())).unwrap();
    assert!(line.starts_with("armed r1"), "{line}");
    let f2 = feed.clone();
    let poke = rt.poke_handle();
    let h = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        f2.update(|s| s.elements[0].value = Some("go".into()));
        poke.poke();
    });
    let t0 = std::time::Instant::now();
    let r = rt.command("wait r1 5s", || Err("no scope needed".into())).unwrap();
    let _ = h.join();
    assert!(r.contains("woke: saw go"), "{r}");
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert!(rt.take_reports().is_empty(), "the wait took the report");
    // A wait that times out says what still runs.
    rt.command("every 10s do press a", || Ok(scope())).unwrap();
    let r = rt.command("wait r2 200ms", || Err(String::new())).unwrap();
    assert!(r.starts_with("still running") && r.contains("r2"), "{r}");
    let r = rt.command("stop r2", || Err(String::new())).unwrap();
    assert!(r.contains("cancelled"), "{r}");
    assert!(rt.command("list", || Err(String::new())).unwrap().contains("no program"));
}

#[test]
fn thread_hooks_see_ends_and_status() {
    let feed = SceneFeed::new(scene());
    let rec = Rec::default();
    let ends = Arc::new(Mutex::new(Vec::new()));
    let lines = Arc::new(Mutex::new(Vec::new()));
    let (e2, l2) = (ends.clone(), lines.clone());
    let mut rt = Runtime::start(
        Limits::default(),
        Box::new(feed.sensors()),
        Box::new(rec.clone()),
        None,
        Hooks {
            on_end: Some(Box::new(move |s| e2.lock().unwrap().push(s.line()))),
            on_status: Some(Box::new(move |v| l2.lock().unwrap().push(v.to_vec()))),
        },
    );
    rt.arm("program feeder\nevery 50ms do press a max 3", scope()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(ends.lock().unwrap().len(), 1);
    let l = lines.lock().unwrap().clone();
    assert!(l.iter().any(|v| v.first().is_some_and(|s| s.starts_with("r1 feeder"))), "{l:?}");
    assert!(l.last().is_some_and(|v| v.is_empty()), "the last status clears");
    rt.shutdown();
}

#[test]
fn cancel_by_voice_selection() {
    let mut r = Rig::new(scene());
    r.arm("program dino\nevery 1s do press a").unwrap();
    r.arm("program feed\nevery 1s do press b").unwrap();
    let sel = crate::voice::parse("stop that one").unwrap();
    let ended = r.core.cancel(&sel, "voice", r.t, &mut r.rec);
    assert_eq!(ended[0].name, "feed");
    let sel = crate::voice::parse("stop watching the dino").unwrap();
    let ended = r.core.cancel(&sel, "voice", r.t, &mut r.rec);
    assert_eq!(ended[0].name, "dino");
}

// ------------------------------------------------------------------------------------------------
// Simulated runs of the worked examples

#[test]
fn every_worked_example_succeeds_in_the_simulator() {
    let cfg = crate::sim::SimConfig::default();
    for e in crate::examples::all() {
        let r = crate::examples::evaluate(&e, 3, &cfg);
        assert_eq!(r.ok, r.runs, "{}: {}", e.name, r.detail);
        assert_eq!(r.missed, 0, "{}: {}", e.name, r.detail);
        if let Some(p50) = crate::sim::percentile(&r.latencies_us, 0.5) {
            assert!(p50 < 30_000, "{}: median {p50} us", e.name);
        }
    }
}

#[test]
fn tick_only_still_meets_the_target_at_60_hz() {
    let cfg = crate::sim::SimConfig {
        event_wake: false,
        ..crate::sim::SimConfig::default()
    };
    let mut all = Vec::new();
    for name in ["fire", "dino", "button", "reaction"] {
        let e = crate::examples::all().into_iter().find(|e| e.name == name).unwrap();
        let r = crate::examples::evaluate(&e, 3, &cfg);
        assert_eq!(r.ok, r.runs, "{}: {}", e.name, r.detail);
        all.extend(r.latencies_us);
    }
    assert!(crate::sim::percentile(&all, 0.5).unwrap() < 30_000);
}

#[test]
fn the_dino_needs_the_reflex_layer() {
    // The same rule with the input landing 100 ms late (a fast local model in the loop) crashes.
    let e = crate::examples::all().into_iter().find(|e| e.name == "dino").unwrap();
    let cfg = crate::sim::SimConfig {
        extra_delay_us: 100_000,
        ..crate::sim::SimConfig::default()
    };
    let r = crate::examples::evaluate(&e, 3, &cfg);
    assert_eq!(r.ok, 0, "{}", r.detail);
}

#[test]
fn feeding_pauses_while_the_user_types_and_catches_up() {
    // The user types from 99 s to 106 s; the feed due at 100 s waits for 1.5 s of quiet after it.
    // (A burst longer than the 10 s of slack in a 50 s period would starve the caterpillar.)
    let mut w = crate::sim::FeedWorld::new(Some((99_000_000, 106_000_000)));
    let cfg = crate::sim::SimConfig {
        duration_us: 200_000_000,
        step_us: 1000,
        ..crate::sim::SimConfig::default()
    };
    let run = crate::sim::run(&mut w, crate::examples::FEED, &cfg);
    assert!(run.ok, "{}", run.detail);
    let feeds: Vec<u64> = run
        .actions
        .iter()
        .filter(|(_, a)| matches!(a, Act::Type { .. }))
        .map(|(t, _)| *t / 1000)
        .collect();
    assert!(feeds.iter().all(|t| !(99_000..107_500).contains(t)), "{feeds:?}");
    assert!(feeds.iter().any(|t| (107_500..108_000).contains(t)), "{feeds:?}");
    let s = run.summary.unwrap();
    assert!(s.stats.paused_user_us > 7_000_000, "{:?}", s.stats);
}
