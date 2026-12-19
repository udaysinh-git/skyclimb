//! `mcp-check --only screen`: the live screen store against one test window this check launches on
//! the second display (the engine runs as a test run, so only that window is fed and captured). A
//! first look over the control pipe, a delta after a click, a delta after a list scroll, a click on
//! a `vN` when the store has one, and the engine's memory. Prints only the test window's scene.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::Client;
use super::features::{TestWin, init, want};
use crate::sys::{pipe, testwin};

fn scene(pipe_name: &str, msg: &str) -> Result<(String, Duration), String> {
    let t = Instant::now();
    let r = pipe::send_long(pipe_name, msg, 256 * 1024).map_err(|e| format!("{msg}: {e} after {} ms", t.elapsed().as_millis()))?;
    let r = r.replace("%0A", "\n").replace("%0D", "\r").replace("%25", "%");
    Ok((r, t.elapsed()))
}

fn seq_of(r: &str) -> u64 {
    r.lines()
        .next()
        .and_then(|l| l.strip_prefix("seq "))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

fn line_ref(outline: &str, needle: &str) -> Option<String> {
    outline
        .lines()
        .find(|l| l.contains(needle))?
        .split_whitespace()
        .find(|w| w.starts_with('e') && w[1..].parse::<u64>().is_ok())
        .map(str::to_string)
}

pub fn run(exe: &Path) -> Result<(), String> {
    // Privacy first: another process's window over the test window is never read.
    overlap(exe)?;
    println!();
    println!("[screen] launching the test window");
    let t = TestWin::spawn_with(exe, testwin::TITLE, super::spot(1), &["--plain", "--topmost"])?;
    let pipe_name = format!("skyclimb-screen-{}", std::process::id());
    let pid = t.child.id().to_string();
    let r = (|| {
        let mut c = Client::start_env(
            exe,
            &[
                "--pointer",
                "off",
                "--test-control",
                "--control-pipe",
                &pipe_name,
                "--approvals",
                "bypass",
            ],
            &[("SKYCLIMB_TEST_ONLY_PID", std::ffi::OsStr::new(&pid))],
        )?;
        let r = checks(&mut c, &pipe_name);
        c.stop();
        r
    })();
    t.end();
    r?;
    arena(exe)
}

/// The arena window (custom-drawn, no UI Automation inside): OCR of its ClearType text, its moving
/// block as a sprite, and a click on a pixel element through the picture path.
fn arena(exe: &Path) -> Result<(), String> {
    println!("[screen] launching the arena");
    let mut tw = std::process::Command::new(exe)
        .args([
            "test-window",
            "--plain",
            "--topmost",
            "--at",
            &format!("{},{}", super::spot(1).0, super::spot(1).1),
        ])
        .env("SKYCLIMB_TEST_ARENA", "1")
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let pid = tw.id();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) && testwin::probe_arena(pid).is_err() {
        thread::sleep(Duration::from_millis(50));
    }
    let pipe_name = format!("skyclimb-screen-a-{}", std::process::id());
    let pid_s = pid.to_string();
    let r = (|| {
        let mut c = Client::start_env(
            exe,
            &[
                "--pointer",
                "off",
                "--test-control",
                "--control-pipe",
                &pipe_name,
                "--approvals",
                "bypass",
            ],
            &[("SKYCLIMB_TEST_ONLY_PID", std::ffi::OsStr::new(&pid_s))],
        )?;
        let r = arena_checks(&mut c, &pipe_name, pid);
        c.stop();
        r
    })();
    let _ = tw.kill();
    let _ = tw.wait();
    r
}

fn arena_checks(c: &mut Client, pipe_name: &str, pid: u32) -> Result<(), String> {
    let mut problems = Vec::new();
    init(c, false)?;
    let (text, _, _) = c.tool("windows", json!({"filter": testwin::ARENA_TITLE}))?;
    let w = super::single_window(&text)?;
    let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
    let has_arena = snap.lines().any(|l| l.contains("\"Arena\""));
    want(&mut problems, "the outline lists the custom-drawn Arena", has_arena);
    // A test run's capture starts with its first scene request.
    let _ = scene(pipe_name, "scene 0")?;
    // The HUD's clock ticks each second and the block moves: changes for the store to read.
    thread::sleep(Duration::from_millis(2500));
    let (r, took) = scene(pipe_name, "scene 0")?;
    let pixel: Vec<&str> = r
        .lines()
        .filter(|l| {
            let l = l.trim_start();
            l.starts_with('v') || l.starts_with('s')
        })
        .collect();
    println!(
        "  scene 0: {} ms, {} bytes, about {} tokens:",
        took.as_millis(),
        r.len(),
        r.len() / 4
    );
    for l in r.lines().take(40) {
        println!("    {l}");
    }
    let hud = pixel.iter().find(|l| l.contains("Score"));
    want(&mut problems, "OCR reads the ClearType HUD (Score)", hud.is_some());
    if let Some(l) = hud {
        if !l.contains("Score 0") {
            println!("  (OCR misread the HUD: {})", l.trim());
        }
        want(
            &mut problems,
            "the HUD reads 'Score' and a number",
            l.contains("Score 0") || l.contains("Score O"),
        );
    }
    // A later delta: what changed in the arena (the clock and the block).
    let seq = seq_of(&r);
    thread::sleep(Duration::from_millis(1200));
    let (d, took) = scene(pipe_name, &format!("scene {seq}"))?;
    println!("  delta after 1.2 s: {} ms, {} bytes", took.as_millis(), d.len());
    for l in d.lines().take(30) {
        println!("    {l}");
    }
    // A pixel element is clickable through the picture path (the HUD sits in our own arena).
    if let Some(v) = hud.and_then(|l| l.split_whitespace().next()) {
        let (t, err, wall) = c.tool("act", json!({"window":w,"ref":v,"op":"click"}))?;
        println!("  act ref {v}: {} ms: {}", wall.as_millis(), t.lines().next().unwrap_or_default());
        if t.contains("the user is active") {
            println!("  (the click waited for the user: someone was using the mouse or keyboard)");
        } else {
            want(&mut problems, &format!("act ref {v} clicks"), !err && !t.starts_with("STOPPED"));
        }
    }
    let (_, results) = testwin::probe_arena(pid)?;
    println!("  arena: {results}");
    let (m, _) = scene(pipe_name, "scene memory")?;
    println!("  engine {m}");
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}

fn checks(c: &mut Client, pipe_name: &str) -> Result<(), String> {
    let mut problems = Vec::new();
    init(c, false)?;
    let (text, _, _) = c.tool("windows", json!({"filter": testwin::TITLE}))?;
    let w = super::single_window(&text)?;
    let _ = c.tool("desk", json!({"op":"focus","window":w}))?;
    // A test run never feeds the real foreground: the window read last stands in for it.
    let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;

    // 1. A first look: the test window's controls, with the engine's refs.
    let (r, took) = scene(pipe_name, "scene 0")?;
    println!(
        "  scene 0: {} ms, {} bytes, about {} tokens",
        took.as_millis(),
        r.len(),
        r.len() / 4
    );
    for l in r.lines().take(14) {
        println!("    {l}");
    }
    want(&mut problems, "first look names the test window's Tap pad", r.contains("Tap pad"));
    // After the capture threads had a moment: pixel elements (vN) may join.
    thread::sleep(Duration::from_millis(1500));
    let (r, took) = scene(pipe_name, "scene 0")?;
    let v_lines: Vec<&str> = r.lines().filter(|l| l.trim_start().starts_with('v')).collect();
    let ocr = r.matches("ocr\"").count();
    println!(
        "  scene 0 again: {} ms, {} bytes; {} pixel lines, {} ocr texts",
        took.as_millis(),
        r.len(),
        v_lines.len(),
        ocr
    );
    for l in v_lines.iter().take(6) {
        println!("    {l}");
    }
    let seq = seq_of(&r);

    // 2. A click, then what changed.
    let tap = line_ref(&snap, "\"Tap pad\"").ok_or("no Tap pad in the outline")?;
    let _ = c.tool("act", json!({"window":w,"ref":tap,"op":"click"}))?;
    thread::sleep(Duration::from_millis(400));
    let (d, took) = scene(pipe_name, &format!("scene {seq}"))?;
    println!("  delta after a click: {} ms, {} bytes", took.as_millis(), d.len());
    for l in d.lines().take(8) {
        println!("    {l}");
    }
    want(&mut problems, "a delta after the click", d.contains(&format!("since={seq}")));
    let seq = seq_of(&d);

    // 3. A list scroll: the delta says what moved.
    if let Some(items) = line_ref(&snap, "list \"Items:\"") {
        let _ = c.tool("batch", json!({"window":w,"steps":[{"op":"scroll","ref":items,"value":"bottom"}]}))?;
        thread::sleep(Duration::from_millis(600));
        let (d, took) = scene(pipe_name, &format!("scene {seq}"))?;
        println!("  delta after a scroll: {} ms, {} bytes", took.as_millis(), d.len());
        for l in d.lines().take(8) {
            println!("    {l}");
        }
        want(&mut problems, "the scroll shows in the delta", !d.contains("(no change)"));
    }

    // 4. A pixel element is clickable through the picture path.
    if let Some(v) = v_lines.first().and_then(|l| l.split_whitespace().next()) {
        let (t, err, wall) = c.tool("act", json!({"window":w,"ref":v,"op":"click"}))?;
        println!("  act ref {v}: {} ms: {}", wall.as_millis(), t.lines().next().unwrap_or_default());
        want(&mut problems, &format!("act ref {v}"), !err || t.contains("gone"));
    } else {
        println!("  (no pixel element to click: every text here has UI Automation)");
    }

    // 5. Memory of the engine with the store running.
    let (m, _) = scene(pipe_name, "scene memory")?;
    println!("  engine {m}");
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}

/// A window of another process (a second test window, standing in for the user's) over part of
/// the arena: nothing in the overlap may appear in a scene, and none of its text.
fn overlap(exe: &Path) -> Result<(), String> {
    println!();
    println!("[screen] privacy: another process's window over the test window");
    let at = super::spot(1);
    let mut arena = std::process::Command::new(exe)
        .args(["test-window", "--plain", "--at", &format!("{},{}", at.0, at.1)])
        .env("SKYCLIMB_TEST_ARENA", "1")
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let pid = arena.id();
    let t = Instant::now();
    let mut ah = 0;
    while t.elapsed() < Duration::from_secs(5) && ah == 0 {
        thread::sleep(Duration::from_millis(50));
        ah = testwin::probe_arena(pid).map(|x| x.0).unwrap_or(0);
    }
    let arect = crate::sys::win32::frame_bounds(ah).ok_or("no arena frame")?;
    // The other window covers the arena's left half (its HUD text included), in front of it.
    let mut other = std::process::Command::new(exe)
        .args([
            "test-window",
            "--plain",
            "--topmost",
            "--title",
            "skyclimb privacy cover",
            "--at",
            &format!("{},{}", arect[0] - 300, arect[1] + 20),
        ])
        .spawn()
        .map_err(|e| format!("spawn cover window: {e}"))?;
    thread::sleep(Duration::from_millis(1500));
    let cover = crate::sys::win32::top_level_windows()
        .into_iter()
        .find(|&h| crate::sys::win32::window_pid(h) == other.id() && crate::sys::win32::title(h).contains("privacy cover"))
        .and_then(crate::sys::win32::frame_bounds);
    let pipe_name = format!("skyclimb-screen-p-{}", std::process::id());
    let pid_s = pid.to_string();
    let r = (|| {
        let cover = cover.ok_or("the cover window did not appear")?;
        let ov = [
            arect[0].max(cover[0]),
            arect[1].max(cover[1]),
            arect[2].min(cover[2]),
            arect[3].min(cover[3]),
        ];
        if ov[0] >= ov[2] || ov[1] >= ov[3] {
            return Err("the cover window does not overlap the arena".to_string());
        }
        println!("  overlap {}x{} px", ov[2] - ov[0], ov[3] - ov[1]);
        let mut c = Client::start_env(
            exe,
            &[
                "--pointer",
                "off",
                "--test-control",
                "--control-pipe",
                &pipe_name,
                "--approvals",
                "bypass",
            ],
            &[("SKYCLIMB_TEST_ONLY_PID", std::ffi::OsStr::new(&pid_s))],
        )?;
        let r = (|| {
            init(&mut c, false)?;
            let (text, _, _) = c.tool("windows", json!({"filter": testwin::ARENA_TITLE}))?;
            let w = super::single_window(&text)?;
            let _ = c.tool("snapshot", json!({"window": w}))?;
            let _ = scene(&pipe_name, "scene 0")?;
            thread::sleep(Duration::from_millis(3000));
            let (r, _) = scene(&pipe_name, "scene 0")?;
            // Element lines: `vN ... @cx,cy ...` (centres).
            let mut inside = 0;
            let mut pixel = 0;
            for l in r.lines() {
                let l = l.trim_start().trim_start_matches(['+', '~']);
                if !(l.starts_with('v') || l.starts_with('s')) {
                    continue;
                }
                pixel += 1;
                if let Some(at) = l.split_whitespace().find_map(|w| w.strip_prefix('@'))
                    && let Some((x, y)) = at.split_once(',')
                    && let (Ok(x), Ok(y)) = (x.parse::<i32>(), y.parse::<i32>())
                    && x >= ov[0]
                    && x < ov[2]
                    && y >= ov[1]
                    && y < ov[3]
                {
                    inside += 1;
                }
            }
            let leaked = ["Open dialog", "Tap pad", "Remove files", "privacy cover"]
                .iter()
                .filter(|t| r.contains(*t))
                .count();
            println!("  scene: {pixel} pixel elements, {inside} inside the overlap, {leaked} of the cover's texts");
            let mut problems = Vec::new();
            want(&mut problems, "nothing inside the overlap is read", inside == 0);
            want(&mut problems, "none of the cover window's text is read", leaked == 0);
            if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
        })();
        c.stop();
        r
    })();
    let _ = other.kill();
    let _ = other.wait();
    let _ = arena.kill();
    let _ = arena.wait();
    r
}
