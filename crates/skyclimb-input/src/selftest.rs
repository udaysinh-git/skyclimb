//! Live selftest. Injects only into the crate's own test window, and only while that window is the
//! foreground window with keyboard focus in its edit control; the injector's guard re-checks this
//! before every chunk, and every chord is checked against a short allow list first.

use serde_json::{Value, json};
use skyclimb_input::backend::ClipSaved;
use skyclimb_input::stop::DEFAULT_STOP_CHORD;
use skyclimb_input::sys::testwin::TestWindow;
use skyclimb_input::text::expected_edit_text;
use skyclimb_input::{
    Action, Button, DragOptions, EscTwiceDetector, GuardKind, Injector, Point, StopHotkey, StopSignal, StopSource, TakeoverConfig,
    TakeoverMonitor, Target, TypeOptions, Verdict, clipboard, sys,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Chords the selftest may press. All are harmless inside an edit control.
const ALLOWED: &[&str] = &[
    "ctrl+a",
    "ctrl+c",
    "home",
    "end",
    "shift+end",
    "shift+left",
    "backspace",
    "esc",
    DEFAULT_STOP_CHORD,
    "shift",
];

pub fn preflight() -> Value {
    let desktop = sys::input_desktop_name();
    let fg = sys::foreground();
    json!({
        "input_desktop": desktop.as_ref().ok(),
        "input_desktop_error": desktop.as_ref().err(),
        "input_desktop_is_ours": sys::input_desktop_ok(),
        "session_locked": sys::session_locked(),
        "foreground_hwnd": fg.map(|h| format!("{h:x}")),
        "foreground_pid": fg.map(|h| sys::window_thread_pid(h).1),
        "own_integrity": format!("{:#x}", sys::own_integrity()),
        "system_idle_ms": sys::system_idle_ms(),
        "virtual_screen": sys::mouse_env(),
        "keys_down": sys::keys_down(),
    })
}

/// Wait until the edit control holds `units` UTF-16 units (or the timeout passes), then read it.
pub fn wait_text(tw: &TestWindow, units: usize, timeout: Duration) -> Option<String> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if tw.text_len() == Some(units) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    tw.text()
}

fn paragraph(n: usize) -> String {
    let words = [
        "skyclimb",
        "types",
        "every",
        "character",
        "exactly",
        "once,",
        "with",
        "Unicode:",
        "नमस्ते",
        "दुनिया,",
        "क्षत्रिय",
        "😀",
        "👍🏽",
        "👨‍👩‍👧",
        "🇮🇳",
        "café",
        "naïve",
        "e\u{301}",
        "a\u{308}",
        "Ω",
        "日本語",
        "±",
        "(quoted)",
        "\"double\"",
        "'single'",
        "100%",
        "#tag",
        "a+b=c;",
        "x/y\\z",
        "[ok]",
        "{done}",
        "~`^",
        "<tags>",
        "|pipe|",
        "?!",
        "@home",
    ];
    let mut s = String::new();
    let mut i = 0;
    while s.chars().count() < n {
        if !s.is_empty() {
            s.push(' ');
        }
        s.push_str(words[i % words.len()]);
        i += 7; // stride through the list so neighbours vary
        if i % words.len() == 0 {
            i += 1;
        }
    }
    s.chars().take(n).collect()
}

struct Report {
    tests: Vec<Value>,
}

impl Report {
    fn add(&mut self, name: &str, pass: Option<bool>, details: Value) {
        let mark = match pass {
            Some(true) => "pass",
            Some(false) => "FAIL",
            None => "skip",
        };
        eprintln!("[{mark}] {name}");
        self.tests.push(json!({"name": name, "result": mark, "details": details}));
    }
}

/// Restores the owner's clipboard when the selftest ends, however it ends.
struct ClipKeeper(Option<ClipSaved>);

impl Drop for ClipKeeper {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            let r = clipboard::restore(&s);
            eprintln!(
                "owner's clipboard restored: {}",
                if r.is_ok() { "yes".to_string() } else { format!("{r:?}") }
            );
        }
    }
}

fn ensure_ready(tw: &TestWindow) -> bool {
    if tw.is_ready() {
        return true;
    }
    if sys::foreground() == Some(tw.hwnd) {
        tw.focus_edit();
    }
    tw.is_ready()
}

struct Run {
    ok: bool,
    cps: f64,
    elapsed_ms: f64,
    detail: Value,
}

fn typing_run(inj: &mut Injector, tw: &TestWindow, text: &str, opts: &TypeOptions) -> Run {
    if !tw.set_text("") || !ensure_ready(tw) {
        return Run {
            ok: false,
            cps: 0.0,
            elapsed_ms: 0.0,
            detail: json!({"error": "test window lost foreground or focus"}),
        };
    }
    let want = expected_edit_text(text, opts.newline);
    let t0 = Instant::now();
    let o = inj.type_text(text, opts);
    let got = wait_text(tw, want.encode_utf16().count(), Duration::from_secs(15));
    let elapsed = t0.elapsed().as_secs_f64();
    let got = got.unwrap_or_default();
    let ok = o.is_done() && got == want;
    let first_diff = (!ok).then(|| {
        got.chars()
            .zip(want.chars())
            .position(|(a, b)| a != b)
            .unwrap_or(got.chars().count().min(want.chars().count()))
    });
    let chars = text.chars().count();
    Run {
        ok,
        cps: chars as f64 / elapsed.max(1e-6),
        elapsed_ms: elapsed * 1000.0,
        detail: json!({
            "chars": chars,
            "chunk_chars": opts.chunk_chars,
            "chunk_delay_ms": opts.chunk_delay_ms,
            "outcome": o,
            "exact": ok,
            "first_difference_at": first_diff,
            "read_back_len": got.chars().count(),
            "expected_len": want.chars().count(),
            "elapsed_ms": (elapsed * 1000.0 * 10.0).round() / 10.0,
            "chars_per_second": (chars as f64 / elapsed.max(1e-6)).round(),
        }),
    }
}

pub fn run(quick: bool) -> i32 {
    let mut rep = Report { tests: vec![] };
    let pre = preflight();
    eprintln!("preflight: {pre}");
    if !sys::input_desktop_ok() {
        print_report(
            &pre,
            "not_run",
            Some(
                "the input desktop is not this process's desktop (locked workstation, UAC prompt or another desktop is active); SendInput would fail and the test window cannot take focus. Unlock the session and run `skyclimb-input selftest` again.",
            ),
            &rep,
        );
        return 3;
    }
    let tw = match TestWindow::open("skyclimb-input selftest (safe to ignore, closes itself)") {
        Ok(t) => t,
        Err(e) => {
            print_report(&pre, "not_run", Some(&format!("could not create the test window: {e}")), &rep);
            return 3;
        }
    };
    if !tw.activate(Duration::from_secs(3)) {
        let fg = sys::foreground();
        tw.close();
        passive_checks(&mut rep);
        print_report(
            &pre,
            "not_run",
            Some(&format!(
                "Windows did not let the test window take the foreground (foreground is still {:?}). The crate does not force focus with input tricks. To run live tests: start `skyclimb-input selftest` from a terminal that is itself the foreground window, or click the test window once when it appears (the selftest waits 3 s).",
                fg.map(|h| format!("{h:x}"))
            )),
            &rep,
        );
        return 3;
    }

    let monitor = TakeoverMonitor::start(TakeoverConfig::default());
    let mut inj = Injector::live();
    inj.set_target(Target::Focus {
        window: tw.hwnd,
        control: tw.edit,
    });
    let rejected = Arc::new(Mutex::new(Vec::<String>::new()));
    let rej = rejected.clone();
    inj.set_policy(Box::new(move |a: &Action| match a {
        Action::Chord { canonical, .. } if !ALLOWED.contains(&canonical.as_str()) => {
            rej.lock().map(|mut v| v.push(canonical.clone())).ok();
            Verdict::Deny("not on the selftest allow list".into())
        }
        _ => Verdict::Allow,
    }));
    match &monitor {
        Ok(m) => {
            inj.attach(m);
            rep.add(
                "takeover monitor starts (raw input sink on a message-only window)",
                Some(true),
                json!({}),
            );
        }
        Err(e) => rep.add(
            "takeover monitor starts (raw input sink on a message-only window)",
            Some(false),
            json!({"error": e}),
        ),
    }
    rep.add(
        "guard passes for own test window",
        Some(inj.check(GuardKind::Keyboard, None).is_ok()),
        json!({"guard": format!("{:?}", inj.check(GuardKind::Keyboard, None))}),
    );

    // Typing: ASCII, Unicode, newline and tab.
    let ascii = "Hello, skyclimb! 0123456789 ~`!@#$%^&*()_+-=[]{}|;':\",./<>?";
    let r = typing_run(&mut inj, &tw, ascii, &TypeOptions::default());
    rep.add("type ASCII", Some(r.ok), r.detail);
    let uni = "नमस्ते दुनिया क्षत्रिय | 😀 👍🏽 👨‍👩‍👧 🇮🇳 | e\u{301} a\u{308} n\u{303} | 日本語 Ω";
    let r = typing_run(&mut inj, &tw, uni, &TypeOptions::default());
    rep.add(
        "type Unicode (Hindi, emoji with ZWJ and skin tone, combining marks, CJK)",
        Some(r.ok),
        r.detail,
    );
    let nl = "line one\nline two\tafter tab\r\nline three";
    let r = typing_run(
        &mut inj,
        &tw,
        nl,
        &TypeOptions {
            tab_as_key: true,
            ..Default::default()
        },
    );
    rep.add("newline as Enter and tab as Tab key", Some(r.ok), r.detail);

    // Pacing sweep on a 2,000 character paragraph.
    let para = paragraph(2000);
    let grid: &[(usize, u64)] = if quick {
        &[(2000, 0), (64, 0), (16, 2)]
    } else {
        &[(2000, 0), (512, 0), (128, 0), (64, 0), (32, 0), (16, 0), (16, 2), (8, 2), (4, 4)]
    };
    let mut sweep = vec![];
    let mut fastest: Option<(f64, usize, u64)> = None;
    let mut all_ok = true;
    for &(chunk, delay) in grid {
        let r = typing_run(
            &mut inj,
            &tw,
            &para,
            &TypeOptions {
                chunk_chars: chunk,
                chunk_delay_ms: delay,
                ..Default::default()
            },
        );
        all_ok &= r.ok;
        if r.ok && fastest.is_none_or(|(c, _, _)| r.cps > c) {
            fastest = Some((r.cps, chunk, delay));
        }
        eprintln!(
            "  pacing chunk={chunk} delay={delay}ms exact={} {:.0} chars/s ({:.0} ms)",
            r.ok, r.cps, r.elapsed_ms
        );
        sweep.push(r.detail);
    }
    let default_run = typing_run(&mut inj, &tw, &para, &TypeOptions::default());
    rep.add(
        "2,000 character paragraph at several pacings",
        Some(all_ok && default_run.ok),
        json!({
            "sweep": sweep,
            "fastest_exact": fastest.map(|(c, chunk, delay)| json!({"chunk_chars": chunk, "chunk_delay_ms": delay, "chars_per_second": c.round()})),
            "default_pacing": default_run.detail,
        }),
    );

    // Clipboard paste with save and restore.
    let owner = clipboard::save();
    let _keeper = ClipKeeper(owner.as_ref().ok().cloned());
    match &owner {
        Err(e) => rep.add(
            "clipboard paste restores previous content",
            None,
            json!({"skipped": format!("could not read the clipboard: {e}")}),
        ),
        Ok(saved) => {
            let marker = format!("skyclimb-selftest-marker-{}", std::process::id());
            let set = clipboard::set_text(&marker, true);
            let r = typing_run(
                &mut inj,
                &tw,
                &para,
                &TypeOptions {
                    via_clipboard: true,
                    ..Default::default()
                },
            );
            let after = clipboard::get_text();
            let restored = after.as_ref().ok().and_then(|o| o.as_deref()) == Some(marker.as_str());
            rep.add(
                "clipboard paste restores previous content",
                Some(set.is_ok() && r.ok && restored),
                json!({
                    "paste": r.detail,
                    "marker_restored": restored,
                    "owner_clipboard_formats_saved": saved.formats.len(),
                    "owner_clipboard_formats_not_copyable": saved.skipped,
                }),
            );
        }
    }

    // Chords that are harmless inside an edit control.
    let mut chord_checks = vec![];
    let mut chord_ok = true;
    let mut check = |name: &str, ok: bool, detail: Value| {
        chord_ok &= ok;
        chord_checks.push(json!({"step": name, "ok": ok, "detail": detail}));
    };
    let settle = || std::thread::sleep(Duration::from_millis(60));
    if tw.set_text("alpha beta gamma") && tw.set_selection(16, 16) && ensure_ready(&tw) {
        let o = inj.press("ctrl+a");
        settle();
        check(
            "ctrl+a selects all",
            o.is_done() && tw.selection() == Some((0, 16)),
            json!({"selection": tw.selection(), "outcome": o}),
        );
        let o = inj.type_text("X", &TypeOptions::default());
        settle();
        check(
            "typing replaces the selection",
            o.is_done() && tw.text().as_deref() == Some("X"),
            json!({}),
        );
    }
    if tw.set_text("hello world") && tw.set_selection(11, 11) && ensure_ready(&tw) {
        let o = inj.press("home");
        settle();
        check(
            "home",
            o.is_done() && tw.selection() == Some((0, 0)),
            json!({"selection": tw.selection()}),
        );
        let o = inj.press("shift+end");
        settle();
        check(
            "shift+end",
            o.is_done() && tw.selection() == Some((0, 11)),
            json!({"selection": tw.selection()}),
        );
        let o = inj.press("end");
        settle();
        check(
            "end",
            o.is_done() && tw.selection() == Some((11, 11)),
            json!({"selection": tw.selection()}),
        );
        for _ in 0..5 {
            inj.press("shift+left");
        }
        settle();
        check(
            "shift+left x5",
            tw.selection() == Some((6, 11)),
            json!({"selection": tw.selection()}),
        );
        let o = inj.press("backspace");
        settle();
        check(
            "backspace deletes the selection",
            o.is_done() && tw.text().as_deref() == Some("hello "),
            json!({}),
        );
    }
    match clipboard::history_enabled() {
        Some(false) if owner.is_ok() => {
            if tw.set_text("copy me") && ensure_ready(&tw) {
                inj.press("ctrl+a");
                let o = inj.press("ctrl+c");
                std::thread::sleep(Duration::from_millis(150));
                let got = clipboard::get_text();
                check(
                    "ctrl+c copies the selection",
                    o.is_done() && got.as_ref().ok().and_then(|g| g.as_deref()) == Some("copy me"),
                    json!({}),
                );
            }
        }
        h => check(
            "ctrl+c copies the selection",
            true,
            json!({"skipped": format!("clipboard history is {h:?}; an unmarked copy would land in the owner's Win+V history, so ctrl+c was not pressed")}),
        ),
    }
    let o = inj.press("win+l");
    check(
        "a chord off the allow list is vetoed before sending",
        matches!(o.status, skyclimb_input::Status::Refused(_)),
        json!({"outcome": o}),
    );
    rep.add("chords inside the edit control", Some(chord_ok), json!(chord_checks));

    // Stop: programmatic trip during a long typing job.
    if tw.set_text("") && ensure_ready(&tw) {
        let stop = inj.stop_signal();
        let progress = inj.progress();
        let at_trip = Arc::new(AtomicUsize::new(usize::MAX));
        let (s, p, a) = (stop.clone(), progress.clone(), at_trip.clone());
        let tripper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            a.store(p.load(Ordering::SeqCst), Ordering::SeqCst);
            s.trip(StopSource::Programmatic);
        });
        let chunk = 8;
        let o = inj.type_text(
            &"a".repeat(4000),
            &TypeOptions {
                chunk_chars: chunk,
                chunk_delay_ms: 5,
                ..Default::default()
            },
        );
        let _ = tripper.join();
        std::thread::sleep(Duration::from_millis(300));
        let len = tw.text_len().unwrap_or(0);
        let at = at_trip.load(Ordering::SeqCst);
        let keys = sys::keys_down();
        let ok = o.status == skyclimb_input::Status::Stopped && len == o.sent && o.sent.saturating_sub(at) <= chunk && keys.is_empty();
        rep.add(
            "stop flag halts typing within one chunk, nothing left down",
            Some(ok),
            json!({"outcome": o, "chars_when_tripped": at, "chars_in_edit": len, "chunk_chars": chunk, "keys_down_after": keys}),
        );
        // Held key released by a stop.
        stop.reset();
        let h = inj.hold("shift");
        let down_while_held = sys::key_down(0x10);
        stop.trip(StopSource::Programmatic);
        let o = inj.type_text("ignored", &TypeOptions::default());
        let up_after = !sys::key_down(0x10);
        rep.add(
            "stop releases held keys",
            Some(h.is_done() && down_while_held && o.status == skyclimb_input::Status::Stopped && up_after),
            json!({"shift_down_while_held": down_while_held, "shift_up_after_stop": up_after}),
        );
        stop.reset();
    }

    // Global stop hotkey: register, then press it inside the test window.
    let stop = inj.stop_signal();
    match StopHotkey::register(DEFAULT_STOP_CHORD, stop.clone()) {
        Err(e) => rep.add(
            "stop hotkey registers and fires",
            Some(false),
            json!({"error": e, "message": e.to_string()}),
        ),
        Ok(hk) => {
            let fired = if ensure_ready(&tw) {
                let o = inj.press(DEFAULT_STOP_CHORD);
                let ev = hk.events().recv_timeout(Duration::from_secs(1)).ok();
                json!({"pressed": o, "event": ev, "stop_flag_set": stop.is_set(), "keys_down_after": sys::keys_down()})
            } else {
                json!({"skipped": "test window not ready"})
            };
            let ok = fired["event"].is_object() && fired["stop_flag_set"] == json!(true);
            rep.add(
                "stop hotkey registers and fires",
                Some(ok),
                json!({"chord": hk.chords(), "result": fired}),
            );
            stop.reset();
        }
    }

    // Esc twice from injected input must not trip; a real keyboard would.
    if let Ok(m) = &monitor {
        let esc_stop = StopSignal::new();
        let det = EscTwiceDetector::start(m, esc_stop.clone(), Duration::from_secs(1));
        let _ = ensure_ready(&tw);
        let a = inj.press("esc");
        let b = inj.press("esc");
        std::thread::sleep(Duration::from_millis(300));
        rep.add(
            "Esc twice ignores our own injected Esc",
            Some(a.is_done() && b.is_done() && !esc_stop.is_set()),
            json!({"tripped": esc_stop.is_set(), "events": det.events().try_iter().count()}),
        );
    }

    // Mouse: click the test button, check pointer accuracy, drag source to target.
    tw.focus_edit();
    inj.set_restore_pointer(true);
    let before_cursor = sys::cursor_pos();
    if let Some(c) = tw.center(tw.button) {
        let n = tw.clicks();
        let o = inj.click(c, Button::Left, 1);
        std::thread::sleep(Duration::from_millis(250));
        let after_cursor = sys::cursor_pos();
        rep.add(
            "click the test button (handler ran, pointer restored)",
            Some(o.is_done() && tw.clicks() == n + 1 && after_cursor == before_cursor),
            json!({"outcome": o, "point": c, "clicks": tw.clicks() - n, "pointer_before": before_cursor, "pointer_after": after_cursor}),
        );
        inj.set_restore_pointer(false);
        let mut misses = vec![];
        for (dx, dy) in [(0, 0), (-100, -7), (37, 91), (-131, 160)] {
            let p = Point::new(c.x + dx, c.y + dy);
            let o = inj.move_to(p);
            std::thread::sleep(Duration::from_millis(30));
            let got = sys::cursor_pos();
            if !o.is_done() || got != Some(p) {
                misses.push(json!({"want": p, "got": got, "outcome": o}));
            }
        }
        rep.add(
            "absolute moves land on the exact physical pixel",
            Some(misses.is_empty()),
            json!({"misses": misses, "virtual_screen": sys::mouse_env()}),
        );
        inj.set_restore_pointer(true);
    }
    if let (Some(from), Some(to)) = (tw.center(tw.source), tw.center(tw.target)) {
        let n = tw.drops();
        let o = inj.drag(from, to, &DragOptions::default());
        std::thread::sleep(Duration::from_millis(250));
        rep.add(
            "drag from source to drop target with intermediate moves",
            Some(o.is_done() && tw.drops() == n + 1 && tw.drag_moves() >= 10),
            json!({"outcome": o, "from": from, "to": to, "moves_seen_by_source": tw.drag_moves(), "drops": tw.drops() - n}),
        );
    }
    if let Some(p) = before_cursor {
        sys::set_cursor_pos(p);
    }

    // Takeover: our own events must not count as the user.
    if let Ok(m) = &monitor {
        std::thread::sleep(Duration::from_millis(200));
        let st = m.stats();
        let idle = sys::system_idle_ms();
        rep.add(
            "takeover detection ignores our own injected input",
            Some(st.our_events > 0 && st.user_active_events == 0),
            json!({
                "stats": st,
                "last_user_input_ms_ago": m.last_user_input().map(|u| u.ago().as_millis() as u64),
                "system_idle_ms_after_injection": idle,
                "note": "GetLastInputInfo idle time is reset by our own injection, which is why it cannot be used for takeover detection",
            }),
        );
    }

    let vetoed = rejected.lock().map(|v| v.clone()).unwrap_or_default();
    drop(inj);
    let keys = sys::keys_down();
    let buttons = sys::buttons_down();
    rep.add(
        "nothing left down at the end",
        Some(keys.is_empty() && buttons.is_empty()),
        json!({"keys": keys, "buttons": buttons, "vetoed_chords": vetoed}),
    );
    tw.close();
    drop(_keeper);
    let failed = rep.tests.iter().filter(|t| t["result"] == "FAIL").count();
    print_report(&pre, if failed == 0 { "pass" } else { "fail" }, None, &rep);
    if failed == 0 { 0 } else { 1 }
}

/// Live checks that send no input at all, for when the test window cannot get the foreground.
fn passive_checks(rep: &mut Report) {
    // The guard must refuse on this desktop: nothing may be sent.
    let mut inj = Injector::live();
    let any = inj.check(GuardKind::Keyboard, None);
    // A target that does not exist, so this can never pass even if a window becomes foreground.
    inj.set_target(Target::Focus {
        window: 0x7FFF_0000,
        control: 0x7FFF_0001,
    });
    let o = inj.type_text("never sent", &TypeOptions::default());
    rep.add(
        "guard refuses live keyboard input with no usable foreground (no input sent)",
        Some(any.is_err() && matches!(o.status, skyclimb_input::Status::Refused(_)) && o.sent == 0),
        json!({"check": format!("{any:?}"), "type_text": o}),
    );
    let p = sys::cursor_pos().unwrap_or(Point::new(10, 10));
    inj.set_target(Target::Window(0x7FFF_0000)); // a window that does not exist
    let o = inj.click(p, Button::Left, 1);
    rep.add(
        "guard refuses a click when the target window is not foreground (no input sent)",
        Some(!o.is_done()),
        json!({"click": o}),
    );
    drop(inj);

    // Raw input sink starts, sees nothing of ours (we send nothing), and stops cleanly.
    match TakeoverMonitor::start(TakeoverConfig::default()) {
        Ok(m) => {
            std::thread::sleep(Duration::from_millis(500));
            rep.add(
                "takeover monitor starts and stops (raw input on a message-only window)",
                Some(true),
                json!({"stats_over_500ms": m.stats()}),
            );
        }
        Err(e) => rep.add(
            "takeover monitor starts and stops (raw input on a message-only window)",
            Some(false),
            json!({"error": e}),
        ),
    }

    // Stop hotkey registration and clean unregistration.
    let s = StopSignal::new();
    match StopHotkey::register_with(DEFAULT_STOP_CHORD, Some("ctrl+alt+shift+f12"), s.clone()) {
        Ok(h) => {
            let chords = h.chords().to_vec();
            drop(h);
            let again = StopHotkey::register(DEFAULT_STOP_CHORD, s.clone()).is_ok();
            rep.add(
                "stop hotkeys register, and unregister on drop",
                Some(again),
                json!({"registered": chords, "re_registered_after_drop": again}),
            );
        }
        Err(e) => rep.add(
            "stop hotkeys register, and unregister on drop",
            Some(false),
            json!({"error": e, "message": e.to_string()}),
        ),
    }
    // A chord another program owns must be reported as taken, not as a generic failure.
    let first = StopHotkey::register("ctrl+alt+shift+f11", s.clone());
    let second = StopHotkey::register("ctrl+alt+shift+f11", s.clone());
    rep.add(
        "registering a taken chord reports AlreadyTaken",
        Some(first.is_ok() && matches!(second, Err(skyclimb_input::HotkeyError::AlreadyTaken { .. }))),
        json!({"second": second.err()}),
    );
    drop(first);

    // Clipboard helpers on the real clipboard: save the owner's content, set our own marker with
    // history exclusion, read it back, restore the owner's content and compare.
    match clipboard::save() {
        Err(e) => rep.add("clipboard save, set, read, restore", None, json!({"skipped": e})),
        Ok(owner) => {
            let owner_text = clipboard::get_text().ok().flatten();
            let marker = format!("skyclimb-selftest-marker-{}", std::process::id());
            let seq0 = clipboard::sequence();
            let set = clipboard::set_text(&marker, true);
            let read = clipboard::get_text();
            let inner = clipboard::with_restored(|| clipboard::set_text("inner value", true));
            let after_inner = clipboard::get_text();
            let restored = clipboard::restore(&owner);
            let back = clipboard::get_text().ok().flatten();
            let ok = set.is_ok()
                && read.as_ref().ok().and_then(|r| r.as_deref()) == Some(marker.as_str())
                && inner.is_ok()
                && after_inner.as_ref().ok().and_then(|r| r.as_deref()) == Some(marker.as_str())
                && restored.is_ok()
                && back == owner_text;
            rep.add(
                "clipboard save, set, read, restore",
                Some(ok),
                json!({
                    "sequence_changed": clipboard::sequence() != seq0,
                    "marker_read_back": read.as_ref().ok().and_then(|r| r.as_deref()) == Some(marker.as_str()),
                    "with_restored_put_marker_back": after_inner.as_ref().ok().and_then(|r| r.as_deref()) == Some(marker.as_str()),
                    "owner_formats_saved": owner.formats.len(),
                    "owner_formats_not_copyable": owner.skipped,
                    "owner_text_restored_exactly": back == owner_text,
                    "history_enabled": clipboard::history_enabled(),
                }),
            );
        }
    }

    // Layout lookups through the real keyboard layout.
    let hkl = sys::foreground_layout();
    let probe: Vec<Value> = [0x41u16, 0x53, 0x25, 0x2E, 0x5B, 0x0D, 0x70]
        .iter()
        .map(|vk| json!({"vk": format!("{vk:#04x}"), "scan_ex": format!("{:#06x}", sys::scan_for_vk(*vk, hkl))}))
        .collect();
    let chars: Vec<Value> = ['a', 'A', '?', '+', '@']
        .iter()
        .map(|c| json!({"char": c.to_string(), "vk_and_shift": sys::vk_key_scan(*c as u16, hkl)}))
        .collect();
    let layout = skyclimb_input::backend::live_layout();
    let strokes = skyclimb_input::chord::resolve(
        &skyclimb_input::parse_chord("ctrl+shift+left").unwrap_or_else(|_| unreachable!()),
        layout.as_ref(),
    );
    let del = skyclimb_input::chord::stroke(0x2E, layout.as_ref());
    let question = skyclimb_input::chord::resolve(
        &skyclimb_input::parse_chord("ctrl+?").unwrap_or_else(|_| unreachable!()),
        layout.as_ref(),
    );
    let ok = matches!(&strokes, Ok(s) if s.len() == 3 && s[2].vk == 0x25 && s[2].scan == 0x4B && s[2].extended && !s[0].extended)
        && del.extended
        && del.scan == 0x53
        && matches!(&question, Ok(s) if s.iter().any(|k| k.vk == 0x10));
    rep.add(
        "layout-aware chord resolution on the real layout (scan codes, extended flags, implied shift)",
        Some(ok),
        json!({
            "hkl": format!("{hkl:#x}"),
            "raw_vk_to_scan_ex": probe,
            "char_to_vk": chars,
            "ctrl+shift+left": strokes.ok(),
            "delete": del,
            "ctrl+?": question.ok(),
            "note": "MapVirtualKeyExW(MAPVK_VK_TO_VSC_EX) gives no 0xE0 prefix for arrows or Delete here, so the crate's own extended-key list sets KEYEVENTF_EXTENDEDKEY",
        }),
    );
    rep.add(
        "integrity level of this process",
        Some(sys::own_integrity() >= 0x2000),
        json!({"own": format!("{:#x}", sys::own_integrity()), "note": "UIPI refusal was not exercised live: no elevated window was available to test against"}),
    );
}

fn print_report(pre: &Value, status: &str, reason: Option<&str>, rep: &Report) {
    let v = json!({"selftest": status, "reason": reason, "preflight": pre, "tests": rep.tests});
    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
}
