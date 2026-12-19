//! `mcp-check --only gesture`: a circle drawn on a picture and Unicode typed into a field, over real
//! MCP stdio, against the test window's stroke canvas (`SKYCLIMB_TEST_CANVAS=1`), which this check
//! launches on the second display when there is one. No model: the check finds the dot from the
//! window's own geometry, asks the engine for a picture, and sends one `act` on that picture.
//!
//! Passes when the canvas measures the stroke at 98 % round or better about its dot, closed (at
//! least one full turn), and drawn in the asked time within tolerance; and when the field holds
//! exactly the typed text (emoji with surrogate pairs, ZWJ sequences, a flag, a keycap, a variation
//! selector and a combining accent). The real pointer moves (this is real input) only over the test
//! window. Self-contained (its own small MCP client), so it can sit under `check` or anywhere.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::extras::vision;
use crate::sys::{testwin, win32};

/// The asked circle: radius in screen pixels and time.
const RADIUS_PX: f64 = 150.0;
const CIRCLE_MS: u64 = 700;
/// Roundness the stroke must reach (the canvas's measure, about the dot).
const MIN_ROUND: f64 = 98.0;
/// Text typed into the field: a surrogate pair, a ZWJ family, a flag, a keycap, a variation selector,
/// a combining accent, the password game's egg, caterpillar, fire and strength emoji.
pub const UNICODE_TEXT: &str = "Paul\u{1F95A}\u{1F41B}\u{1F525} \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{1F1EE}\u{1F1F3} 1\u{FE0F}\u{20E3} \u{2764}\u{FE0F} e\u{301} \u{1F3CB}\u{FE0F}\u{200D}\u{2642}\u{FE0F} XXXV";

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    next: u64,
}

impl Mcp {
    fn start(exe: &Path, args: &[&str], test_pid: u32) -> Result<Mcp, String> {
        let mut child = Command::new(exe)
            .arg("serve")
            .env("SKYCLIMB_PAIR", crate::check::check_pair())
            // Confined to the test window's process, and the test run's own acting role, so the
            // check's main engine does not make this one read-only.
            .env("SKYCLIMB_TEST_ONLY_PID", test_pid.to_string())
            .env_remove("SKYCLIMB_POINTER")
            .env_remove("SKYCLIMB_APPROVALS")
            .env_remove("SKYCLIMB_MODE")
            .env_remove("SKYCLIMB_STOP_KEY")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn serve: {e}"))?;
        let out = child.stdout.take().ok_or("no stdout")?;
        let stdin = child.stdin.take();
        let (tx, rx) = channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Mcp { child, stdin, rx, next: 1 })
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        let s = self.stdin.as_mut().ok_or("stdin closed")?;
        writeln!(s, "{v}").and_then(|_| s.flush()).map_err(|e| e.to_string())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let line = self
                .rx
                .recv_timeout(Duration::from_secs(60))
                .map_err(|_| format!("{method}: no response within 60 s"))?;
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("bad JSON from server: {e}"))?;
            if v.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(err) = v.get("error") {
                return Err(format!("{method}: {err}"));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// A tool call: (text, is_error, wall time).
    fn tool(&mut self, name: &str, args: Value) -> Result<(String, bool, Duration), String> {
        let t = Instant::now();
        let r = self.request("tools/call", json!({"name":name,"arguments":args}))?;
        let text = r["content"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let err = r["isError"].as_bool().unwrap_or(false);
        println!(
            "--- {name}: {:.0} ms{}\n{}",
            t.elapsed().as_secs_f64() * 1000.0,
            if err { " (error)" } else { "" },
            text.trim_end()
        );
        Ok((text, err, t.elapsed()))
    }

    fn stop(mut self) {
        drop(self.stdin.take());
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn want(problems: &mut Vec<String>, name: &str, ok: bool) {
    println!("  [{}] {name}", if ok { "ok" } else { "FAIL" });
    if !ok {
        problems.push(name.to_string());
    }
}

/// Top left for the test window: on the display right of the primary when there is one.
fn spot() -> (i32, i32) {
    let mons = skyclimb_winops::monitors().value;
    mons.iter()
        .find(|m| m.bounds.left >= 2560)
        .or_else(|| mons.first())
        .map_or((80, 80), |m| (m.bounds.left + 40, m.bounds.top + 40))
}

/// The first `wN` on the line naming `title`.
fn window_ref(listing: &str, title: &str) -> Option<String> {
    listing
        .lines()
        .find(|l| l.contains(title))?
        .split_whitespace()
        .find(|w| w.starts_with('w') && w[1..].parse::<u64>().is_ok())
        .map(str::to_string)
}

/// The first `eN` on the outline line containing `needle`.
fn element_ref(outline: &str, needle: &str) -> Option<String> {
    outline
        .lines()
        .find(|l| l.contains(needle))?
        .split_whitespace()
        .find(|w| w.starts_with('e') && w[1..].parse::<u64>().is_ok())
        .map(str::to_string)
}

/// `cN dD WxH`: (capture ref, width, height).
fn capture_line(text: &str) -> Option<(String, u32, u32)> {
    let mut it = text.lines().next()?.split_whitespace();
    let c = it.next().filter(|c| vision::capture_ref(c).is_some())?.to_string();
    let _ = it.next()?;
    let (w, h) = it.next()?.split_once('x')?;
    Some((c, w.parse().ok()?, h.parse().ok()?))
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[gesture] launching the test window with its stroke canvas");
    if win32::session_locked() {
        crate::check::skip("gesture: the session is locked, so no real input can be sent");
        return Ok(());
    }
    let at = spot();
    let mut tw = Command::new(exe)
        .args([
            "test-window",
            "--title",
            "skyclimb gesture test",
            "--at",
            &format!("{},{}", at.0, at.1),
        ])
        .env("SKYCLIMB_TEST_CANVAS", "1")
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let pid = tw.id();
    let t = Instant::now();
    let mut canvas = None;
    while t.elapsed() < Duration::from_secs(5) && canvas.is_none() {
        thread::sleep(Duration::from_millis(50));
        canvas = testwin::probe_canvas(pid).ok();
    }
    let r = match canvas {
        Some(_) => checks(exe, pid),
        None => Err("the canvas window did not appear".into()),
    };
    let _ = tw.kill();
    let _ = tw.wait();
    r
}

fn checks(exe: &Path, pid: u32) -> Result<(), String> {
    let mut c = Mcp::start(
        exe,
        &["--pointer", "off", "--approvals", "bypass", "--drag", "on", "--images", "on"],
        pid,
    )?;
    let r = flows(&mut c, pid);
    c.stop();
    r
}

fn flows(c: &mut Mcp, pid: u32) -> Result<(), String> {
    let mut problems = Vec::new();
    c.request(
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"mcp-check","version":"0"}}),
    )?;
    c.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    let (list, _, _) = c.tool("windows", json!({"filter": testwin::CANVAS_TITLE}))?;
    let w = window_ref(&list, testwin::CANVAS_TITLE).ok_or("the canvas window is not listed")?;

    // 1. A circle around the dot, by picture pixels, as the model would do it.
    println!();
    println!("[gesture] circle");
    let state = testwin::probe_canvas(pid)?;
    let frame = win32::window_rect(state.hwnd).ok_or("canvas window rect")?;
    let (r, _, _) = c.tool("snapshot", json!({"window":w,"image":"window png"}))?;
    let (cap, pw, ph) = capture_line(&r).ok_or("no capture line from snapshot image")?;
    let pic = vision::Capture {
        id: 0,
        src: frame,
        w: pw,
        h: ph,
        display: 0,
        hwnd: 0,
        frame,
        at: Instant::now(),
    };
    let (ix, iy) = pic.image_point(state.dot.0, state.dot.1);
    let k = (frame[2] - frame[0]) as f64 / pw as f64;
    let radius = RADIUS_PX / k;
    let value = format!("circle r{radius:.1} t{CIRCLE_MS}");
    let at = format!("{:.1},{:.1}", ix, iy);
    // Today's route (op click with a gesture value), then op drag once serve takes it.
    for (op, required) in [("click", true), ("drag", false)] {
        let before = testwin::probe_canvas(pid)?.stroke;
        let (text, err, wall) = c.tool("act", json!({"window":cap,"op":op,"ref":at,"value":value}))?;
        if !required && err && text.contains("only click") {
            println!("  (op drag on a picture is not wired in serve yet: skipped)");
            continue;
        }
        want(
            &mut problems,
            &format!("act {op} with a circle on {cap}"),
            !err && text.starts_with("drew circle"),
        );
        let t = Instant::now();
        let mut line = before.clone();
        while t.elapsed() < Duration::from_secs(2) && line == before {
            thread::sleep(Duration::from_millis(30));
            line = testwin::probe_canvas(pid)?.stroke;
        }
        println!("  canvas: {line}  (tool call {:.0} ms)", wall.as_secs_f64() * 1000.0);
        match skyclimb_input::gesture::parse_stroke_line(&line) {
            Some((round, closed, ms, n)) => {
                want(&mut problems, &format!("{op}: round {round:.2} >= {MIN_ROUND}"), round >= MIN_ROUND);
                want(&mut problems, &format!("{op}: closed"), closed);
                want(
                    &mut problems,
                    &format!("{op}: drawn in {ms} ms (asked {CIRCLE_MS}, plus press and release pauses)"),
                    (CIRCLE_MS..=CIRCLE_MS + 400).contains(&ms),
                );
                want(&mut problems, &format!("{op}: {n} points seen by the canvas"), n >= 60);
            }
            None => want(&mut problems, &format!("{op}: the canvas measured a stroke"), false),
        }
    }

    // 1b. The dot found in the picture's own pixels, to under a picture pixel.
    let (text, err, _) = c.tool("find", json!({"window":cap,"name":"dot"}))?;
    println!("  {}", text.lines().next().unwrap_or_default());
    let found = text
        .split("centre ")
        .nth(1)
        .and_then(|s| s.split(':').next())
        .and_then(|p| p.split_once(','))
        .and_then(|(a, b)| Some((a.parse::<f64>().ok()?, b.parse::<f64>().ok()?)));
    match found {
        Some((fx, fy)) if !err => {
            let off = (fx - ix).hypot(fy - iy);
            println!("  dot at {fx:.2},{fy:.2}, the canvas says {ix:.2},{iy:.2}: {off:.2} picture px off");
            want(&mut problems, &format!("find dot within 0.75 picture px ({off:.2})"), off <= 0.75);
        }
        _ => want(&mut problems, "find dot on the picture", false),
    }

    // 2. Unicode typed into a field.
    println!();
    println!("[gesture] unicode typing");
    let (outline, _, _) = c.tool("snapshot", json!({"window": w}))?;
    let field = element_ref(&outline, "edit \"Type here").ok_or("no Type here field in the outline")?;
    let (_, err, _) = c.tool("act", json!({"window":w,"ref":field,"op":"type","value":UNICODE_TEXT}))?;
    want(&mut problems, "type into Type here", !err);
    let typed = testwin::probe_canvas(pid)?.typed;
    println!("  field holds {typed:?}");
    want(&mut problems, "the field holds exactly the typed text", typed == UNICODE_TEXT);

    // 3. Key plans in the field: a found range deleted, text typed after a found word, a held
    // shift selection replaced, and a held key that takes its time.
    println!();
    println!("[gesture] key plans");
    type Change = Box<dyn Fn(&mut String)>;
    let plans: [(&str, Change); 3] = [
        ("select \"XXXV\" delete", Box::new(|s: &mut String| *s = s.replacen("XXXV", "", 1))),
        ("caret after \"Paul\" type \"ok\"", Box::new(|s: &mut String| s.insert_str(4, "ok"))),
        (
            "caret 0, down shift, right x2, up shift, type \"Q\"",
            Box::new(|s: &mut String| s.replace_range(0..2, "Q")),
        ),
    ];
    for (plan, change) in plans {
        // Each plan against what the field held just before it.
        let mut expect = testwin::probe_canvas(pid)?.typed;
        change(&mut expect);
        let (text, err, wall) = c.tool("act", json!({"window":w,"ref":field,"op":"press","value":plan}))?;
        let typed = testwin::probe_canvas(pid)?.typed;
        println!("  {plan}: {:.0} ms, field holds {typed:?}", wall.as_secs_f64() * 1000.0);
        if err {
            println!("  {}", text.trim());
        }
        want(&mut problems, &format!("press {plan}"), !err && typed == expect);
    }
    let (text, err, wall) = c.tool("act", json!({"window":w,"ref":field,"op":"press","value":"hold right 300"}))?;
    println!("  hold right 300: {:.0} ms", wall.as_secs_f64() * 1000.0);
    want(
        &mut problems,
        "hold right 300 takes its 300 ms",
        !err && wall >= Duration::from_millis(300),
    );
    if err {
        println!("  {}", text.trim());
    }
    let (text, err, _) = c.tool("act", json!({"window":w,"ref":field,"op":"press","value":"caret 1 enter"}))?;
    want(
        &mut problems,
        "a plan with enter is refused",
        text.contains("own step") && text.contains("nothing was sent"),
    );
    let _ = err;

    // 4. The field read back with its counts (and formatting, where the app gives it).
    let r: u64 = field.trim_start_matches('e').parse().unwrap_or(0);
    let (text, err, _) = c.tool("snapshot", json!({"window":w,"image":format!("e{r} text")}))?;
    for l in text.lines().take(4) {
        println!("  {l}");
    }
    let now = testwin::probe_canvas(pid)?.typed;
    let seen = skyclimb_input::text::clusters(&now).len();
    want(
        &mut problems,
        &format!("e{r} text counts {seen} seen characters"),
        !err && (text.contains(&format!(" {seen} seen")) || text.contains("no text pattern")),
    );
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}
