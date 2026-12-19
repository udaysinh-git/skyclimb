//! `mcp-check --only reflex`: reflex programs (`watch` batch steps) against the test arena this
//! check launches on the second display (`SKYCLIMB_TEST_ARENA=1`, topmost). A `Claim` button that
//! enables after a delay, an `Inbox` edit where `#` (to delete) and `@` (to keep) appear in turn,
//! and a block to press space at. The arena times each reaction from the screen change to the
//! input it received; nothing else is touched.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::Client;
use super::features::{init, want};
use crate::sys::testwin;

fn line_ref(outline: &str, needle: &str) -> Option<String> {
    outline
        .lines()
        .find(|l| l.contains(needle))?
        .split_whitespace()
        .find(|w| w.starts_with('e') && w[1..].parse::<u64>().is_ok())
        .map(str::to_string)
}

/// The numbers after `name` in the arena's results line.
fn times(results: &str, name: &str) -> Vec<u32> {
    results
        .split('|')
        .find_map(|p| p.trim().strip_prefix(name))
        .map(|v| v.split_whitespace().filter_map(|x| x.parse().ok()).collect())
        .unwrap_or_default()
}

fn field(results: &str, name: &str) -> u32 {
    times(results, name).first().copied().unwrap_or(0)
}

fn stats(v: &[u32]) -> String {
    if v.is_empty() {
        return "none".into();
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    let p = |q: f64| s[((s.len() - 1) as f64 * q).round() as usize];
    format!("n={} p50 {} ms, p90 {} ms, max {} ms", s.len(), p(0.5), p(0.9), s[s.len() - 1])
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[reflex] launching the arena");
    let at = super::spot(1);
    let mut tw = std::process::Command::new(exe)
        .args(["test-window", "--plain", "--topmost", "--at", &format!("{},{}", at.0, at.1)])
        .env("SKYCLIMB_TEST_ARENA", "1")
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let pid = tw.id();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) && testwin::probe_arena(pid).is_err() {
        thread::sleep(Duration::from_millis(50));
    }
    let pid_s = pid.to_string();
    let r = (|| {
        let mut c = Client::start_env(
            exe,
            &["--pointer", "off", "--approvals", "bypass"],
            &[("SKYCLIMB_TEST_ONLY_PID", std::ffi::OsStr::new(&pid_s))],
        )?;
        let r = checks(&mut c, pid);
        c.stop();
        r
    })();
    let _ = tw.kill();
    let _ = tw.wait();
    r
}

fn watch(c: &mut Client, w: &str, value: &str) -> Result<(String, bool, Duration), String> {
    c.tool("batch", json!({"window": w, "steps": [{"op": "watch", "value": value}]}))
}

fn checks(c: &mut Client, pid: u32) -> Result<(), String> {
    let mut problems = Vec::new();
    init(c, false)?;
    let (text, _, _) = c.tool("windows", json!({"filter": testwin::ARENA_TITLE}))?;
    let w = super::single_window(&text)?;
    let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
    let inbox = line_ref(&snap, "edit \"Inbox:").ok_or("no Inbox edit in the outline")?;
    let arena = line_ref(&snap, "\"Arena\"").ok_or("no Arena in the outline")?;
    let _ = c.tool("desk", json!({"op": "focus", "window": w}))?;

    // Refusals first: mixed steps, a parse error, our own windows are never a scope.
    let (t, err, _) = c.tool(
        "batch",
        json!({"window": w, "steps": [{"op": "watch", "value": "list"}, {"op": "click", "ref": arena}]}),
    )?;
    want(
        &mut problems,
        "watch mixed with other steps is refused",
        err && t.contains("only step"),
    );
    let (t, err, _) = watch(c, &w, "when enabled(button 'Claim') do clik button 'Claim'")?;
    println!("  parse error: {}", t.lines().next().unwrap_or_default());
    want(&mut problems, "a misspelt program is not armed", err || t.contains("not armed"));

    // 1. A button that enables after a delay: click it each time, for 9 s.
    let (t, err, _) = watch(c, &w, "program claim for 9s; when enabled(button 'Claim') do click button 'Claim'")?;
    println!("  arm: {}", t.lines().next().unwrap_or_default());
    want(&mut problems, "the claim program is armed", !err && t.contains("armed r"));
    let (t, _, wall) = watch(c, &w, "wait last 12s")?;
    println!(
        "  claim ended after {} ms: {}",
        wall.as_millis(),
        t.lines().next().unwrap_or_default()
    );
    let (_, res) = testwin::probe_arena(pid)?;
    let claim = times(&res, "claim");
    println!("  claim reactions (enabled to click received): {}", stats(&claim));
    want(&mut problems, "the button was clicked at least twice", claim.len() >= 2);

    // 2. Markers: delete every `#`, keep every `@`, for 9 s.
    let (t, err, _) = watch(
        c,
        &w,
        &format!("program inbox for 9s; when value({inbox}) contains '#' do delete '#' in {inbox}"),
    )?;
    println!("  arm: {}", t.lines().next().unwrap_or_default());
    want(&mut problems, "the inbox program is armed", !err && t.contains("armed r"));
    let before = times(&res, "marker").len();
    let (t, _, _) = watch(c, &w, "wait last 12s")?;
    println!("  inbox ended: {}", t.lines().next().unwrap_or_default());
    let (_, res) = testwin::probe_arena(pid)?;
    let marker: Vec<u32> = times(&res, "marker").into_iter().skip(before).collect();
    println!("  marker reactions (# appended to # gone): {}", stats(&marker));
    println!("  {res}");
    want(&mut problems, "markers were deleted", marker.len() >= 3);
    want(&mut problems, "no kept marker was lost", field(&res, "lost") == 0);

    // 3. The block: press space when it passes the line (pixels; refused when the scene has none).
    let r = crate::sys::win32::top_level_windows()
        .into_iter()
        .find(|&h| crate::sys::win32::window_pid(h) == pid && crate::sys::win32::class_name(h) == testwin::ARENA_CLASS)
        .and_then(crate::sys::win32::client_origin);
    if let Some((ox, oy)) = r {
        // The arena child sits at (10, 10) in the window's client area, inside a 1 px border.
        let (ax, ay) = (ox + 11, oy + 11);
        let _ = c.tool("act", json!({"window": w, "ref": arena, "op": "click"}))?;
        let prog = format!(
            "program dino for 10s; let o = blob(#303030 in {},{},{},{} leftmost); when o.left < {} do press space",
            ax,
            ay + 100,
            testwin::ARENA_W - 2,
            80,
            ax + testwin::ARENA_LINE
        );
        let (t, err, _) = watch(c, &w, &prog)?;
        println!("  arm: {}", t.lines().next().unwrap_or_default());
        if err {
            println!("  (block program not armed: {})", t.lines().next().unwrap_or_default());
        } else {
            let before = times(&res, "block").len();
            let (t, _, _) = watch(c, &w, "wait last 13s")?;
            println!("  dino ended: {}", t.lines().next().unwrap_or_default());
            let (_, res) = testwin::probe_arena(pid)?;
            let block: Vec<u32> = times(&res, "block").into_iter().skip(before).collect();
            println!(
                "  block reactions (frame painted past the line to space received): {}",
                stats(&block)
            );
            println!("  {res}");
            want(&mut problems, "the block was reacted to", block.len() >= 3);
        }
    }

    // Stop: an armed program ends on `stop all`, and `list` says none run.
    let _ = watch(c, &w, "program idle for 60s; every 5s do note 'tick'")?;
    let (t, _, _) = watch(c, &w, "stop all")?;
    want(
        &mut problems,
        "stop all ends a program",
        t.contains("ended") || t.contains("stopped"),
    );
    let (t, _, _) = watch(c, &w, "list")?;
    println!("  list after stop: {}", t.lines().next().unwrap_or_default());
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}
