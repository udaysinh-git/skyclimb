//! `mcp-check --only dino`: the runner rule on the dino stand-in (`sys/testdino.rs`), no model.
//! Per seed: a fresh game at top speed (13), the rule armed through a `watch` batch step, then
//! how long it survived. `SKYCLIMB_DINO_SEEDS` (default 10) and `SKYCLIMB_DINO_SECS` (default 65).

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use super::Client;
use super::features::init;
use crate::sys::testdino;

fn field(res: &str, name: &str) -> f64 {
    res.split('|')
        .find_map(|p| p.trim().strip_prefix(name))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

pub fn run(exe: &Path) -> Result<(), String> {
    let seeds: u64 = std::env::var("SKYCLIMB_DINO_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(10);
    let secs: u64 = std::env::var("SKYCLIMB_DINO_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(65);
    println!();
    println!("[dino] {seeds} seed(s), {secs} s each at top speed");
    let mut survived = 0;
    let first: u64 = std::env::var("SKYCLIMB_DINO_FIRST").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    for seed in first..first + seeds {
        match one(exe, seed, secs) {
            Ok((top, res)) => {
                println!("  seed {seed}: survived {top:.1} s at top speed | {res}");
                if top >= 60.0 {
                    survived += 1;
                }
            }
            Err(e) => println!("  seed {seed}: {e}"),
        }
    }
    println!("  {survived} of {seeds} seeds survived 60 s at top speed");
    if survived * 10 >= seeds * 7 {
        Ok(())
    } else {
        Err(format!("only {survived} of {seeds} seeds survived 60 s"))
    }
}

fn one(exe: &Path, seed: u64, secs: u64) -> Result<(f64, String), String> {
    let at = super::spot(1);
    let mut tw = std::process::Command::new(exe)
        .args(["test-window", "--plain", "--at", &format!("{},{}", at.0, at.1)])
        .env("SKYCLIMB_TEST_DINO", "1")
        .env("SKYCLIMB_TEST_DINO_SEED", seed.to_string())
        .env(
            "SKYCLIMB_TEST_DINO_SCALE",
            std::env::var("SKYCLIMB_DINO_SCALE").unwrap_or_else(|_| "1".into()),
        )
        .env(
            "SKYCLIMB_TEST_DINO_SPEED",
            std::env::var("SKYCLIMB_DINO_SPEED").unwrap_or_else(|_| "6".into()),
        )
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let pid = tw.id();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) && testdino::probe(pid).is_err() {
        thread::sleep(Duration::from_millis(50));
    }
    let pid_s = pid.to_string();
    let pipe = format!("skyclimb-dino-check-{}", std::process::id());
    let r = (|| {
        let (_, g, _) = testdino::probe(pid)?;
        let mut c = Client::start_env(
            exe,
            &[
                "--pointer",
                "off",
                "--approvals",
                "bypass",
                "--test-control",
                "--control-pipe",
                &pipe,
            ],
            &[("SKYCLIMB_TEST_ONLY_PID", std::ffi::OsStr::new(&pid_s))],
        )?;
        let r = (|| {
            init(&mut c, false)?;
            let (text, _, _) = c.tool("windows", json!({"filter": testdino::DINO_TITLE}))?;
            let w = super::single_window(&text)?;
            let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
            let game = snap
                .lines()
                .find(|l| l.contains("\"Game\""))
                .and_then(|l| l.split_whitespace().find(|x| x.starts_with('e') && x[1..].parse::<u64>().is_ok()))
                .ok_or("no Game element")?
                .to_string();
            let _ = c.tool("desk", json!({"op": "focus", "window": w}))?;
            let _ = c.tool("act", json!({"window": w, "ref": game, "op": "click"}))?;
            let _ = g;
            // The engine finds the game itself (`runner`), as for the real one.
            let prog = format!("runner for {secs}s");
            let (t, err, _) = c.tool("batch", json!({"window": w, "steps": [{"op": "watch", "value": prog}]}))?;
            if err {
                return Err(format!("not armed: {}", t.lines().next().unwrap_or_default()));
            }
            println!("    {}", t.lines().next().unwrap_or_default());
            let end = Instant::now() + Duration::from_secs(secs + 2);
            thread::sleep(Duration::from_secs(secs.min(8)));
            if let Ok(l) = crate::sys::pipe::send(&pipe, "reflex list") {
                println!("    {}", l.lines().filter(|l| !l.starts_with("  ")).collect::<Vec<_>>().join(" | "));
            }
            while Instant::now() < end {
                let (t, _, _) = c.tool("batch", json!({"window": w, "steps": [{"op": "watch", "value": "wait last 35s"}]}))?;
                if t.contains("no program to wait for") {
                    break;
                }
                if std::env::var_os("SKYCLIMB_DINO_VERBOSE").is_some() {
                    for l in t.lines().filter(|l| !l.trim().is_empty()).take(20) {
                        println!("      | {l}");
                    }
                }
            }
            let (_, _, res) = testdino::probe(pid)?;
            Ok((field(&res, "top"), res))
        })();
        c.stop();
        r
    })();
    let _ = tw.kill();
    let _ = tw.wait();
    r
}

/// `mcp-check --only chrome-dino`: the same, model-free, on a real Chrome window the caller opened
/// at chrome://dino (`SKYCLIMB_DINO_PID`, its own browser process). Presses Space to start, waits
/// for the start animation, arms `runner restart`, then prints the watch's status and timing every
/// 10 s and the end report (game-over notes carry the scores). `SKYCLIMB_DINO_SECS` (default 120).
pub fn run_chrome(exe: &Path) -> Result<(), String> {
    let pid: u32 = std::env::var("SKYCLIMB_DINO_PID")
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or("set SKYCLIMB_DINO_PID")?;
    let secs: u64 = std::env::var("SKYCLIMB_DINO_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
    let pid_s = pid.to_string();
    let pipe = format!("skyclimb-dino-chrome-{}", std::process::id());
    let mut c = Client::start_env(
        exe,
        &["--approvals", "bypass", "--test-control", "--control-pipe", &pipe],
        &[("SKYCLIMB_TEST_ONLY_PID", std::ffi::OsStr::new(&pid_s))],
    )?;
    let r = (|| {
        init(&mut c, false)?;
        let (text, _, _) = c.tool("windows", json!({}))?;
        let w = super::single_window(&text)?;
        println!("  windows: {}", text.lines().next().unwrap_or_default());
        let _ = c.tool("desk", json!({"op": "focus", "window": w}))?;
        // Chrome does not open chrome:// pages from its command line: type it in the address bar.
        let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
        let bar = snap
            .lines()
            .find(|l| l.contains("edit \"Address and search bar\""))
            .and_then(|l| l.split_whitespace().next())
            .ok_or("no address bar")?
            .to_string();
        let (t, err, _) = c.tool(
            "batch",
            json!({"window": w, "steps": [{"op": "type", "ref": bar, "value": "chrome://dino"}, {"op": "press", "value": "enter"}]}),
        )?;
        if err {
            return Err(format!("address bar: {}", t.lines().next().unwrap_or_default()));
        }
        thread::sleep(Duration::from_millis(1500));
        if std::env::var_os("SKYCLIMB_RUNNER_DEBUG").is_some() {
            let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
            for l in snap.lines().take(25) {
                println!("  snap {l}");
            }
        }
        // Focus the page (a click on it), then Space starts the game.
        let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
        let page = snap
            .lines()
            .find(|l| l.contains("document \"chrome://dino"))
            .and_then(|l| l.split_whitespace().next())
            .ok_or("no dino page")?
            .to_string();
        let (t, err, _) = c.tool("act", json!({"window": w, "ref": page, "op": "click"}))?;
        if err {
            return Err(format!("page click refused: {}", t.lines().next().unwrap_or_default()));
        }
        let (t, err, _) = c.tool("batch", json!({"window": w, "steps": [{"op": "press", "value": "space"}]}))?;
        if err {
            return Err(format!("space refused: {}", t.lines().next().unwrap_or_default()));
        }
        thread::sleep(Duration::from_millis(1500));
        let t0 = Instant::now();
        let mut armed = c.tool(
            "batch",
            json!({"window": w, "steps": [{"op": "watch", "value": format!("runner restart for {secs}s")}]}),
        )?;
        for _ in 0..2 {
            if !armed.1 {
                break;
            }
            println!("  arm retry: {}", armed.0.lines().next().unwrap_or_default());
            // The game may not have started: focus the page and press Space again.
            let _ = c.tool("desk", json!({"op": "focus", "window": w}))?;
            let _ = c.tool("act", json!({"window": w, "ref": page, "op": "click"}))?;
            let _ = c.tool("batch", json!({"window": w, "steps": [{"op": "press", "value": "space"}]}))?;
            thread::sleep(Duration::from_millis(1500));
            armed = c.tool(
                "batch",
                json!({"window": w, "steps": [{"op": "watch", "value": format!("runner restart for {secs}s")}]}),
            )?;
        }
        let (t, err, _) = armed;
        println!("  arm {} ms: {}", t0.elapsed().as_millis(), t.lines().next().unwrap_or_default());
        if err {
            return Err("not armed".into());
        }
        let end = Instant::now() + Duration::from_secs(secs + 3);
        while Instant::now() < end {
            thread::sleep(Duration::from_secs(10));
            match crate::sys::pipe::send(&pipe, "reflex list") {
                Ok(l) if l.contains("no program runs") => break,
                Ok(l) => println!("  {}", l.lines().next().unwrap_or_default()),
                Err(e) => println!("  list: {e}"),
            }
        }
        let (t, _, _) = c.tool("batch", json!({"window": w, "steps": [{"op": "watch", "value": "wait last 5s"}]}))?;
        for l in t
            .lines()
            .filter(|l| l.contains("ended") || l.contains("score") || l.contains("note"))
            .take(40)
        {
            println!("  | {l}");
        }
        let (snap, _, _) = c.tool("snapshot", json!({"window": w}))?;
        for l in snap.lines().filter(|l| l.contains("HI ") || l.contains("GAME")).take(5) {
            println!("  score text: {}", l.trim());
        }
        Ok(())
    })();
    c.stop();
    r
}
