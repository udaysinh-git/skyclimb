//! `mcp-check --only hang`: a hung UIA provider does not take the server down. Drives two windows this
//! check launches: a test window with hanging controls (`test-window --hang-ms`) and a healthy one. The
//! "Slow:" edit blocks inside Value.SetValue (its WM_SETTEXT handler sleeps `HANG_MS`), so the UIA
//! call itself hangs. Shows that an act on the hanging control returns `unknown` at the deadline, the UIA
//! worker is replaced, the healthy window reads at normal speed right after, old refs resolve after
//! re-validation, a stop cancels a hung call, a crashed worker is replaced, and no worker outlives the
//! server.

use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Client, find_ref, ms, newest_serve_log, single_window};
use crate::sys::{pipe, win32};

const HANG_MS: u64 = 8000;
const HANG_TITLE: &str = "skyclimb hang window";
const OK_TITLE: &str = "skyclimb healthy window";

struct Win {
    child: Child,
}

impl Win {
    fn spawn(exe: &Path, title: &str, at: (i32, i32), hang: bool) -> Result<Win, String> {
        let mut cmd = Command::new(exe);
        cmd.args(["test-window", "--title", title, "--at", &format!("{},{}", at.0, at.1)]);
        if hang {
            cmd.args(["--hang-ms", &HANG_MS.to_string()]);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn test-window: {e}"))?;
        let pid = child.id();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(50));
            if win32::top_level_windows()
                .into_iter()
                .any(|h| win32::window_pid(h) == pid && win32::class_name(h) == crate::sys::testwin::MAIN_CLASS && win32::info(h).visible)
            {
                return Ok(Win { child });
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(format!("test window {title:?} did not appear"))
    }

    fn end(mut self) {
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

fn call(c: &mut Client, label: &str, tool: &str, args: Value) -> Result<(String, bool, Duration), String> {
    let (text, err, wall) = c.tool(tool, args)?;
    println!("--- {label}: {} ms{}", ms(wall), if err { " (error)" } else { "" });
    println!("{}", text.trim_end());
    Ok((text, err, wall))
}

/// UIA worker processes of the server: (pid, start time).
fn workers(server: u32) -> Vec<(u32, u64)> {
    win32::child_processes(server)
        .into_iter()
        .filter(|(_, n)| n.eq_ignore_ascii_case("skyclimb.exe"))
        .map(|(p, _)| (p, win32::process_start(p)))
        .collect()
}

/// The active worker pid from the newest snapshot record in this server's log.
fn active_pid() -> Option<u32> {
    let text = std::fs::read_to_string(newest_serve_log()?).ok()?;
    text.lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["op"] == "snapshot")
        .and_then(|v| v["worker_pid"].as_u64())
        .map(|p| p as u32)
}

fn mem_line(server: u32) -> String {
    let mb = |p: u32| win32::process_memory(p).map_or("?".into(), |m| format!("{:.1}", m.working_set as f64 / 1048576.0));
    let ws: Vec<String> = workers(server).iter().map(|(p, _)| format!("worker {p} {} MB", mb(*p))).collect();
    format!("server {} MB, {}", mb(server), ws.join(", "))
}

/// The first `button "Dup"` ref of an outline.
fn first_dup(outline: &str) -> Result<String, String> {
    outline
        .lines()
        .find(|l| l.trim_start().contains(" button \"Dup\""))
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_string)
        .ok_or_else(|| "no Dup button".to_string())
}

/// The status word of an act header: `w1 r3→r4 verified 12ms` gives `verified`.
fn status(text: &str) -> &str {
    text.lines().next().and_then(|l| l.split(' ').nth(2)).unwrap_or("")
}

pub fn run(exe: &Path, in_process: bool) -> Result<(), String> {
    println!();
    if in_process {
        println!("[hang] skipped: --in-process has no worker to replace");
        return Ok(());
    }
    println!("[hang] launching a hanging test window ({HANG_MS} ms) and a healthy one");
    let h = Win::spawn(exe, HANG_TITLE, super::spot(0), true)?;
    let b = match Win::spawn(exe, OK_TITLE, super::spot(620), false) {
        Ok(b) => b,
        Err(e) => {
            h.end();
            return Err(e);
        }
    };
    // The server log name has one-second resolution: keep this server's log separate.
    thread::sleep(Duration::from_millis(1100));
    let pipe_name = format!("skyclimb-hang-{}", std::process::id());
    let r = flows(exe, &pipe_name);
    h.end();
    b.end();
    r
}

fn flows(exe: &Path, pipe_name: &str) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut c = Client::start(exe, &["--log", "--pointer", "off", "--test-control", "--control-pipe", pipe_name])?;
    let server = c.child.id();
    let mut seen: Vec<(u32, u64)> = Vec::new();
    let note_workers = |seen: &mut Vec<(u32, u64)>| {
        for w in workers(server) {
            if !seen.contains(&w) {
                seen.push(w);
            }
        }
    };
    let r = (|| -> Result<(), String> {
        c.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"mcp-check","version":"0"}}),
        )?;
        c.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        thread::sleep(Duration::from_millis(300));
        note_workers(&mut seen);
        let (t, _, _) = call(&mut c, "windows (hang)", "windows", json!({"filter":HANG_TITLE}))?;
        let wh = single_window(&t)?;
        let (t, _, _) = call(&mut c, "windows (healthy)", "windows", json!({"filter":OK_TITLE}))?;
        let wb = single_window(&t)?;
        let (oh, _, _) = call(&mut c, "snapshot hang window", "snapshot", json!({"window":wh}))?;
        let hang = find_ref(&oh, "button", Some("Hang"))?;
        let slow = find_ref(&oh, "edit", Some("Slow:"))?;
        let stall = find_ref(&oh, "button", Some("Stall"))?;
        let dup_h = first_dup(&oh)?;
        let mut normal = Vec::new();
        let mut ob = String::new();
        for i in 0..3 {
            let (o, _, wall) = c.tool("snapshot", json!({"window":wb}))?;
            normal.push(wall);
            if i == 0 {
                println!("--- snapshot healthy window: {} ms\n{}", ms(wall), o.trim_end());
            }
            ob = o;
        }
        normal.sort();
        let normal_ms = normal[1];
        println!("  healthy snapshot, median of 3: {} ms", ms(normal_ms));
        let dup_b = first_dup(&ob)?;
        let w0 = workers(server);
        let active0 = active_pid();
        println!(
            "  workers before: {:?}, active {:?}; memory: {}",
            w0.iter().map(|w| w.0).collect::<Vec<_>>(),
            active0,
            mem_line(server)
        );
        want(
            &mut problems,
            "one worker process runs (no standby by default)",
            w0.len() == 1 && active0.is_some(),
        );

        println!("\n== act on the hanging control ==");
        let t_hang = Instant::now();
        let (t, _, wall) = call(
            &mut c,
            "act set_value on the Slow edit",
            "act",
            json!({"window":wh,"ref":slow,"op":"set_value","value":"x"}),
        )?;
        want(&mut problems, "act returns unknown", status(&t) == "unknown");
        want(
            &mut problems,
            "at the 5 s deadline (between 4.5 and 7 s)",
            wall >= Duration::from_millis(4500) && wall <= Duration::from_millis(7000),
        );
        note_workers(&mut seen);
        let (o, e, wall_b) = call(&mut c, "snapshot healthy window right after", "snapshot", json!({"window":wb}))?;
        let active1 = active_pid();
        let w1 = workers(server);
        println!(
            "  workers after: {:?}, active {:?}; memory: {}",
            w1.iter().map(|w| w.0).collect::<Vec<_>>(),
            active1,
            mem_line(server)
        );
        want(
            &mut problems,
            "the worker pid changed and the old worker is gone",
            active1.is_some() && active1 != active0 && w0.iter().filter(|w| Some(w.0) == active0).all(|w| !win32::process_alive(w.0, w.1)),
        );
        want(
            &mut problems,
            &format!(
                "healthy snapshot within normal time ({} ms, normal {} ms)",
                ms(wall_b),
                ms(normal_ms)
            ),
            !e && o.contains(&dup_b) && wall_b <= (normal_ms * 3).max(Duration::from_millis(500)),
        );
        let (t, _, _) = call(
            &mut c,
            "act click Dup in the healthy window, ref from before the hang",
            "act",
            json!({"window":wb,"ref":dup_b,"op":"click"}),
        )?;
        want(
            &mut problems,
            "old ref in the healthy window resolves",
            matches!(status(&t), "dispatched" | "verified"),
        );
        let (t, _, _) = call(
            &mut c,
            "act in the hang window before re-validation",
            "act",
            json!({"window":wh,"ref":dup_h,"op":"click"}),
        )?;
        want(
            &mut problems,
            "the hang window asks for re-validation first",
            t.contains("re-validation"),
        );
        let left = Duration::from_millis(HANG_MS + 500).saturating_sub(t_hang.elapsed());
        println!("  waiting {} ms for the hang to end", left.as_millis());
        thread::sleep(left);
        let (o, _, _) = call(&mut c, "snapshot hang window (re-validation)", "snapshot", json!({"window":wh}))?;
        want(
            &mut problems,
            "old refs keep their numbers after re-validation",
            o.contains(&format!("{dup_h} button \"Dup\"")),
        );
        let (t, _, _) = call(
            &mut c,
            "act click Dup with the old ref",
            "act",
            json!({"window":wh,"ref":dup_h,"op":"click"}),
        )?;
        want(
            &mut problems,
            "old ref acts after re-validation",
            matches!(status(&t), "dispatched" | "verified"),
        );

        println!("\n== stop while a call hangs ==");
        let pn = pipe_name.to_string();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(600));
            pipe::send(&pn, "stop")
        });
        let t_stop = Instant::now();
        let (t, _, wall) = call(
            &mut c,
            "act set_value on the Slow edit, stop at 600 ms",
            "act",
            json!({"window":wh,"ref":slow,"op":"set_value","value":"y"}),
        )?;
        let _ = stopper.join();
        want(
            &mut problems,
            &format!("stop cancels the hung call ({} ms)", ms(wall)),
            wall < Duration::from_millis(2500) && t.contains("stopped"),
        );
        // A stop holds until the user resumes; the pop-up sends `resume` with the next request.
        let r = crate::check::resume(pipe_name)?;
        want(&mut problems, "resume after the stop", r.starts_with("resumed g"));
        let (_, e, _) = call(&mut c, "snapshot healthy window after the stop", "snapshot", json!({"window":wb}))?;
        let active2 = active_pid();
        note_workers(&mut seen);
        want(
            &mut problems,
            "a new worker after the stop",
            !e && active2.is_some() && active2 != active1,
        );
        let left = Duration::from_millis(HANG_MS + 500).saturating_sub(t_stop.elapsed());
        thread::sleep(left);

        // A click is posted, so the click returns; what hangs is the read after it. UIA's own
        // connection timeout (2 s) answers those reads before the server's deadline does.
        println!("\n== blocked click handler and WM_GETOBJECT stall (informative) ==");
        let _ = call(&mut c, "snapshot hang window", "snapshot", json!({"window":wh}))?;
        for (what, r) in [("Hang", &hang), ("Stall", &stall)] {
            let t0 = Instant::now();
            let (t, _, wall) = call(
                &mut c,
                &format!("act click {what}"),
                "act",
                json!({"window":wh,"ref":r,"op":"click"}),
            )?;
            let (_, e, wall_b) = c.tool("snapshot", json!({"window":wb}))?;
            note_workers(&mut seen);
            println!(
                "  {what}: act {} ({} ms); healthy snapshot right after {} ms{}; worker replaced: {}",
                status(&t),
                ms(wall),
                ms(wall_b),
                if e { " (error)" } else { "" },
                active_pid() != active2
            );
            thread::sleep(Duration::from_millis(HANG_MS + 500).saturating_sub(t0.elapsed()));
            let _ = c.tool("snapshot", json!({"window":wh}))?;
        }

        println!("\n== worker crash ==");
        let _ = c.tool("snapshot", json!({"window":wb}))?;
        let active3 = active_pid().ok_or("no active worker pid in the log")?;
        win32::kill_own_child(active3)?;
        println!("  terminated worker {active3}");
        let (o, e, wall) = call(&mut c, "snapshot healthy window after the crash", "snapshot", json!({"window":wb}))?;
        note_workers(&mut seen);
        want(
            &mut problems,
            &format!("a crashed worker is replaced and the read retried ({} ms)", ms(wall)),
            !e && o.contains(&dup_b) && active_pid().is_some_and(|p| p != active3),
        );
        println!("  memory at the end: {}", mem_line(server));
        Ok(())
    })();
    note_workers(&mut seen);
    c.stop();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) && seen.iter().any(|w| win32::process_alive(w.0, w.1)) {
        thread::sleep(Duration::from_millis(50));
    }
    let stray: Vec<u32> = seen.iter().filter(|w| win32::process_alive(w.0, w.1)).map(|w| w.0).collect();
    println!(
        "  worker processes seen: {}; still running after the server exited: {stray:?}",
        seen.len()
    );
    want(&mut problems, "no stray worker processes at exit", stray.is_empty());
    r?;
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} check(s) failed: {}", problems.len(), problems.join("; ")))
    }
}
