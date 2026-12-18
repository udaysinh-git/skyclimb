//! skyclimb-input: a small CLI over the library, for tests.
//!
//! Live commands default to the crate's own test window and refuse to run when that window is not
//! the foreground window with focus in its edit control. `--hwnd` targets another window (still
//! guarded); `--dry-run` prints the INPUT records instead of sending them.
#![deny(unsafe_code)]

mod selftest;

use serde_json::{Value, json};
use skyclimb_input::sys::testwin::TestWindow;
use skyclimb_input::{
    Action, Button, DragOptions, Injector, Newline, Point, StopHotkey, StopSignal, TakeoverConfig, TakeoverMonitor, Target, TypeOptions,
    Verdict, stop, sys,
};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: skyclimb-input <command> [options]
  type <text>    [--chunk N] [--delay MS] [--clipboard] [--newline enter|shift-enter|unicode] [--tab-key]
  press <chord>  [--allow-consequential]
  click          [--at X,Y] [--button left|right|middle] [--count N]
  drag           [--from X,Y --to X,Y] [--steps N] [--duration MS]
  monitor        [--secs N]            print takeover events (passive)
  stop-test      [--chord C] [--second C] [--secs N] [--auto]
  selftest       [--quick]             live tests in the crate's own test window
  testwin        [--secs N]            open the test window and wait
  preflight                            can live input run on this desktop now?
common: --dry-run (record, do not send), --hwnd HEX [--focus HEX] (target another window, guarded)";

struct Args {
    pos: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

impl Args {
    fn parse(v: Vec<String>) -> Args {
        let takes_value = |f: &str| {
            !matches!(
                f,
                "--dry-run" | "--clipboard" | "--tab-key" | "--allow-consequential" | "--auto" | "--quick" | "--restore-pointer"
            )
        };
        let mut pos = vec![];
        let mut flags = vec![];
        let mut it = v.into_iter();
        while let Some(a) = it.next() {
            if a.starts_with("--") {
                let val = if takes_value(&a) { it.next() } else { None };
                flags.push((a, val));
            } else {
                pos.push(a);
            }
        }
        Args { pos, flags }
    }
    fn has(&self, f: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == f)
    }
    fn get(&self, f: &str) -> Option<&str> {
        self.flags.iter().find(|(k, _)| k == f).and_then(|(_, v)| v.as_deref())
    }
    fn num<T: std::str::FromStr>(&self, f: &str, d: T) -> T {
        self.get(f).and_then(|v| v.parse().ok()).unwrap_or(d)
    }
    fn point(&self, f: &str) -> Option<Point> {
        let (x, y) = self.get(f)?.split_once(',')?;
        Some(Point::new(x.trim().parse().ok()?, y.trim().parse().ok()?))
    }
    fn hwnd(&self, f: &str) -> Option<isize> {
        let v = self.get(f)?;
        isize::from_str_radix(v.trim_start_matches("0x"), 16).ok()
    }
}

fn print(v: Value) {
    println!("{}", serde_json::to_string(&v).unwrap_or_default());
}

fn main() {
    sys::set_process_dpi_aware();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let cmd = args[0].clone();
    let a = Args::parse(args[1..].to_vec());
    let code = match cmd.as_str() {
        "type" | "press" | "click" | "drag" => action(&cmd, &a),
        "monitor" => monitor(&a),
        "stop-test" => stop_test(&a),
        "selftest" => selftest::run(a.has("--quick")),
        "testwin" => testwin(&a),
        "preflight" => {
            print(selftest::preflight());
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

/// A policy for CLI use: consequential chords need --allow-consequential, and in test window mode
/// they are never allowed (they would escape the edit control).
fn cli_policy(allow: bool) -> skyclimb_input::injector::Policy {
    Box::new(move |act: &Action| match (act, act.consequence()) {
        (Action::Text { .. }, _) => Verdict::Allow,
        (_, Some(c)) if !allow => Verdict::Deny(format!("{c:?}: pass --allow-consequential with --hwnd to send this")),
        _ => Verdict::Allow,
    })
}

fn action(cmd: &str, a: &Args) -> i32 {
    let dry = a.has("--dry-run");
    let explicit = a.hwnd("--hwnd");
    let (mut inj, log) = if dry {
        let (i, l) = Injector::dry_run();
        (i, Some(l))
    } else {
        (Injector::live(), None)
    };
    // Test window mode unless dry run or an explicit target was given.
    let tw = if !dry && explicit.is_none() {
        let tw = match TestWindow::open("skyclimb-input test window") {
            Ok(t) => t,
            Err(e) => {
                print(json!({"status": "not_run", "reason": format!("could not create test window: {e}")}));
                return 1;
            }
        };
        if !tw.activate(Duration::from_secs(3)) {
            print(
                json!({"status": "not_run", "reason": "the test window could not take the foreground with focus in its edit control", "foreground": sys::foreground()}),
            );
            tw.close();
            return 1;
        }
        inj.set_target(Target::Focus {
            window: tw.hwnd,
            control: tw.edit,
        });
        Some(tw)
    } else {
        match (explicit, a.hwnd("--focus")) {
            (Some(w), Some(f)) => inj.set_target(Target::Focus { window: w, control: f }),
            (Some(w), None) => inj.set_target(Target::Window(w)),
            _ => inj.set_target(if dry {
                Target::Focus { window: 1, control: 2 }
            } else {
                Target::Any
            }),
        };
        None
    };
    // Dry runs send nothing, so they may record anything; live consequential chords need the flag
    // and an explicit --hwnd target, and are never sent into the test window.
    inj.set_policy(cli_policy(dry || (a.has("--allow-consequential") && tw.is_none())));
    inj.set_restore_pointer(a.has("--restore-pointer") || tw.is_some());
    let monitor = if dry {
        None
    } else {
        TakeoverMonitor::start(TakeoverConfig::default()).ok()
    };
    if let Some(m) = &monitor {
        inj.attach(m);
    }
    let mut extra = json!({});
    let outcome = match cmd {
        "type" => {
            let text = a.pos.first().cloned().unwrap_or_default();
            let newline = match a.get("--newline") {
                Some("shift-enter") => Newline::ShiftEnter,
                Some("unicode") => Newline::Unicode,
                _ => Newline::Enter,
            };
            let opts = TypeOptions {
                chunk_chars: a.num("--chunk", skyclimb_input::injector::DEFAULT_CHUNK_CHARS),
                chunk_delay_ms: a.num("--delay", skyclimb_input::injector::DEFAULT_CHUNK_DELAY_MS),
                via_clipboard: a.has("--clipboard"),
                tab_as_key: a.has("--tab-key"),
                newline,
                ..Default::default()
            };
            let o = inj.type_text(&text, &opts);
            if let Some(tw) = &tw {
                let want = skyclimb_input::text::expected_edit_text(&text, newline);
                let got = selftest::wait_text(tw, want.encode_utf16().count(), Duration::from_secs(5));
                // Report equality and lengths only: typed text is never printed.
                extra = json!({"read_back_matches": got.as_deref() == Some(want.as_str()), "expected_len": want.chars().count(), "read_back_len": got.map(|g| g.chars().count())});
            }
            o
        }
        "press" => inj.press(a.pos.first().map(String::as_str).unwrap_or("")),
        "click" => {
            let p = a.point("--at").or_else(|| tw.as_ref().and_then(|t| t.center(t.button)));
            let button = match a.get("--button") {
                Some("right") => Button::Right,
                Some("middle") => Button::Middle,
                _ => Button::Left,
            };
            let before = tw.as_ref().map(|t| t.clicks());
            let o = match p {
                Some(p) => inj.click(p, button, a.num("--count", 1)),
                None => {
                    print(json!({"status": "error", "reason": "--at X,Y is required with --hwnd"}));
                    return 2;
                }
            };
            if let (Some(t), Some(b)) = (&tw, before) {
                std::thread::sleep(Duration::from_millis(300));
                extra = json!({"button_handler_ran": t.clicks() > b});
            }
            o
        }
        _ => {
            let from = a.point("--from").or_else(|| tw.as_ref().and_then(|t| t.center(t.source)));
            let to = a.point("--to").or_else(|| tw.as_ref().and_then(|t| t.center(t.target)));
            let (Some(from), Some(to)) = (from, to) else {
                print(json!({"status": "error", "reason": "--from and --to are required with --hwnd"}));
                return 2;
            };
            let before = tw.as_ref().map(|t| t.drops());
            let o = inj.drag(
                from,
                to,
                &DragOptions {
                    steps: a.num("--steps", 20),
                    duration_ms: a.num("--duration", 300),
                    ..Default::default()
                },
            );
            if let (Some(t), Some(b)) = (&tw, before) {
                std::thread::sleep(Duration::from_millis(300));
                extra = json!({"dropped_on_target": t.drops() > b, "moves_seen_by_source": t.drag_moves()});
            }
            o
        }
    };
    let mut out = json!({"command": cmd, "backend": inj.backend_name(), "outcome": outcome, "check": extra});
    if let Some(l) = log {
        out["batches"] = serde_json::to_value(l.lock().map(|l| l.batches.clone()).unwrap_or_default()).unwrap_or_default();
    }
    drop(inj);
    if let Some(t) = tw {
        t.close();
    }
    print(out);
    if outcome.is_done() { 0 } else { 1 }
}

fn monitor(a: &Args) -> i32 {
    let secs: u64 = a.num("--secs", 10);
    let m = match TakeoverMonitor::start(TakeoverConfig::default()) {
        Ok(m) => m,
        Err(e) => {
            print(json!({"status": "error", "reason": e}));
            return 1;
        }
    };
    let rx = m.subscribe();
    eprintln!("watching raw input for {secs} s (keys are not recorded, only that a key was pressed)");
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
            print(serde_json::to_value(ev).unwrap_or_default());
        }
    }
    print(json!({"stats": m.stats(), "system_idle_ms": skyclimb_input::takeover::system_idle_ms()}));
    0
}

fn stop_test(a: &Args) -> i32 {
    let stop = StopSignal::new();
    let chord = a.get("--chord").unwrap_or(stop::DEFAULT_STOP_CHORD).to_string();
    let hk = StopHotkey::register_with(&chord, a.get("--second"), stop.clone());
    let reg = match &hk {
        Ok(h) => json!({"registered": h.chords()}),
        Err(e) => json!({"registered": false, "error": e, "message": e.to_string()}),
    };
    // A long dry-run typing job, paced like a real one, that the stop must cut short.
    let (mut inj, log) = Injector::dry_run();
    if let Ok(mut l) = log.lock() {
        l.real_time = true;
    }
    inj.set_stop(stop.clone());
    let progress = inj.progress();
    let auto = a.has("--auto");
    let secs: u64 = a.num("--secs", 10);
    let trip_at = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    if auto {
        let (s, p, t) = (stop.clone(), progress.clone(), trip_at.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            t.store(p.load(std::sync::atomic::Ordering::SeqCst), std::sync::atomic::Ordering::SeqCst);
            s.trip(skyclimb_input::StopSource::Programmatic);
        });
    } else {
        eprintln!("press {chord} within {secs} s to stop the (dry-run) typing job");
    }
    let chars = (secs * 1000 / 5 * 8) as usize; // enough chunks to run for `secs`
    let o = inj.type_text(
        &"x".repeat(chars),
        &TypeOptions {
            chunk_chars: 8,
            chunk_delay_ms: 5,
            ..Default::default()
        },
    );
    let held = log.lock().map(|l| l.held.is_empty()).unwrap_or(false);
    let at = trip_at.load(std::sync::atomic::Ordering::SeqCst);
    print(json!({
        "hotkey": reg,
        "outcome": o,
        "stop_source": stop.source(),
        "progress_at_trip": (at != usize::MAX).then_some(at),
        "within_one_chunk": (at != usize::MAX).then(|| o.sent.saturating_sub(at) <= 8),
        "nothing_held_after_stop": held,
        "live_keys_down": sys::keys_down(),
    }));
    0
}

fn testwin(a: &Args) -> i32 {
    let secs: u64 = a.num("--secs", 30);
    let tw = match TestWindow::open("skyclimb-input test window") {
        Ok(t) => t,
        Err(e) => {
            print(json!({"status": "error", "reason": e}));
            return 1;
        }
    };
    let ready = tw.activate(Duration::from_secs(3));
    print(
        json!({"hwnd": format!("{:x}", tw.hwnd), "edit": format!("{:x}", tw.edit), "button": format!("{:x}", tw.button), "ready": ready}),
    );
    std::thread::sleep(Duration::from_secs(secs));
    tw.close();
    0
}
