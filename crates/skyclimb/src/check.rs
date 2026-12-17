//! `mcp-check`: speaks MCP over stdio to a child `skyclimb serve`, the way Claude Code would, and
//! drives only windows this command launched (Calculator, then a Notepad scratch tab).
//!
//! With `--pointer a,b,c` the Calculator flow runs once per pointer mode, each against a fresh server and
//! a fresh Calculator, while a sampler checks that the real pointer and the foreground window are left alone.
//!
//! Notepad restores the owner's session into new windows, so Notepad output is filtered: only
//! lines that mention our scratch file or the text we wrote are printed, the rest are counted.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::apps;
use crate::mutate;
use crate::pointer::Mode;
use crate::sys::uia::{Limits, Strategy, Worker, calculator_display};
use crate::sys::win32;

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    next_id: u64,
}

struct Reply {
    result: Value,
    bytes: usize,
    wall: Duration,
}

impl Client {
    fn start(args: &[&str]) -> Result<Client, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .arg("serve")
            .args(args)
            .env_remove("SKYCLIMB_POINTER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn serve: {e}"))?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stdin = child.stdin.take();
        let (tx, rx) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Client {
            child,
            stdin,
            rx,
            next_id: 1,
        })
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        let s = self.stdin.as_mut().ok_or("stdin closed")?;
        writeln!(s, "{v}").and_then(|_| s.flush()).map_err(|e| e.to_string())
    }

    /// Wall time is from writing the request to reading the matching response line.
    fn request(&mut self, method: &str, params: Value) -> Result<Reply, String> {
        let id = self.next_id;
        self.next_id += 1;
        let t = Instant::now();
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let line = self
                .rx
                .recv_timeout(Duration::from_secs(60))
                .map_err(|_| format!("{method}: no response within 60 s"))?;
            let wall = t.elapsed();
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("bad JSON from server: {e}"))?;
            if v.get("id") != Some(&json!(id)) {
                continue; // a notification or another id
            }
            if let Some(err) = v.get("error") {
                return Err(format!("{method}: {err}"));
            }
            return Ok(Reply {
                result: v.get("result").cloned().unwrap_or(Value::Null),
                bytes: line.len(),
                wall,
            });
        }
    }

    fn tool(&mut self, name: &str, args: Value) -> Result<(String, bool, Duration), String> {
        let r = self.request("tools/call", json!({"name":name,"arguments":args}))?;
        let text = r.result["content"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        let is_error = r.result["isError"].as_bool().unwrap_or(false);
        Ok((text, is_error, r.wall))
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
    }
}

fn tab_state_dir() -> PathBuf {
    PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default())
        .join("Packages\\Microsoft.WindowsNotepad_8wekyb3d8bbwe\\LocalState\\TabState")
}

/// (file count, total bytes) under Notepad's TabState folder. Names and contents are not read.
pub fn tab_state() -> (u64, u64) {
    fn walk(p: &std::path::Path, acc: &mut (u64, u64)) {
        let Ok(rd) = std::fs::read_dir(p) else { return };
        for e in rd.flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() => walk(&e.path(), acc),
                Ok(m) => {
                    acc.0 += 1;
                    acc.1 += m.len();
                }
                Err(_) => {}
            }
        }
    }
    let mut acc = (0, 0);
    walk(&tab_state_dir(), &mut acc);
    acc
}

/// The ref of the single line `eN <role> "<name>"...`; error if none or several.
fn find_ref(outline: &str, role: &str, name: Option<&str>) -> Result<String, String> {
    let want = match name {
        Some(n) => format!("{role} \"{n}\""),
        None => role.to_string(),
    };
    let hits: Vec<&str> = outline
        .lines()
        .filter_map(|l| {
            let (r, rest) = l.trim_start().split_once(' ')?;
            let rest = rest.strip_prefix(&want)?;
            (r.starts_with('e') && (rest.is_empty() || rest.starts_with(' '))).then_some(r)
        })
        .collect();
    match hits.as_slice() {
        [r] => Ok(r.to_string()),
        [] => Err(format!("no line for {want}")),
        many => Err(format!("{} lines for {want}", many.len())),
    }
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1000.0)
}

/// The window ref from a `windows` result that must hold exactly one line.
fn single_window(text: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with('w')).collect();
    match lines.as_slice() {
        [l] => Ok(l.split(' ').next().unwrap_or_default().to_string()),
        other => Err(format!("expected one window line, got {}", other.len())),
    }
}

/// One timed call: name, wall time, and for acts the engine ms and pointer note from the result header.
struct Timed {
    name: String,
    wall: Duration,
    header: Option<(String, String)>,
}

fn timed(name: impl Into<String>, wall: Duration) -> Timed {
    Timed {
        name: name.into(),
        wall,
        header: None,
    }
}

/// (engine time, pointer note) from an act header such as `w1 r4→r5 dispatched 108ms +ptr 140ms`.
fn header_times(diff: &str) -> Option<(String, String)> {
    let first = diff.lines().next()?;
    let toks: Vec<&str> = first.split(' ').collect();
    let eng = toks.get(3).filter(|t| t.ends_with("ms"))?.to_string();
    let ptr = toks
        .iter()
        .position(|t| *t == "+ptr")
        .and_then(|i| toks.get(i + 1))
        .map(|t| t.to_string())
        .unwrap_or_default();
    Some((eng, ptr))
}

#[derive(Debug, Default, Clone, Copy)]
struct Watch {
    samples: u64,
    /// Samples where the foreground window belonged to the server (its overlay) or to this process.
    fg_ours: u64,
    fg_changes: u64,
    cursor_changes: u64,
}

/// Samples GetForegroundWindow and GetCursorPos every 5 ms until stopped. Read only.
fn watch(server_pid: u32, stop: Arc<AtomicBool>) -> thread::JoinHandle<Watch> {
    let me = std::process::id();
    thread::spawn(move || {
        let mut w = Watch::default();
        let (mut fg0, mut cur0) = (win32::foreground(), win32::cursor_pos());
        while !stop.load(Ordering::Relaxed) {
            let fg = win32::foreground();
            let cur = win32::cursor_pos();
            let pid = win32::window_pid(fg);
            w.samples += 1;
            w.fg_ours += u64::from(fg != 0 && (pid == server_pid || pid == me));
            w.fg_changes += u64::from(fg != fg0);
            w.cursor_changes += u64::from(cur != cur0);
            (fg0, cur0) = (fg, cur);
            thread::sleep(Duration::from_millis(5));
        }
        w
    })
}

/// Pointer lines of the newest `runs/*-serve.jsonl` (written by the child with `--log`).
fn pointer_summary() -> Option<String> {
    let newest = std::fs::read_dir("runs")
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with("-serve.jsonl"))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())?;
    let text = std::fs::read_to_string(newest.path()).ok()?;
    let mut out = String::new();
    for l in text.lines() {
        let v: Value = serde_json::from_str(l).ok()?;
        if v["op"] != "act" {
            continue;
        }
        out.push_str(&format!(
            "  act {:<22} engine {:>6.1} ms  block {:>5.1} ms  anim {:>7}  hit {:<5} off {:>4} px  calls {} superseded {} corrected {} errors {}\n",
            v["pattern"].as_str().unwrap_or("?"),
            v["us"].as_f64().unwrap_or(0.0) / 1000.0,
            v["ptr_block_us"].as_f64().unwrap_or(0.0) / 1000.0,
            v["ptr_anim_us"].as_f64().map_or("pending".into(), |a| format!("{:.0} ms", a / 1000.0)),
            v["ptr_hit"].as_bool().map_or("-".into(), |b| b.to_string()),
            v["ptr_off_px"].as_u64().map_or("-".into(), |x| x.to_string()),
            v["ptr_calls"],
            v["ptr_superseded"],
            v["ptr_corrected"],
            v["ptr_errors"],
        ));
    }
    Some(out)
}

fn start_client(mode: Mode) -> Result<(Client, Vec<Timed>), String> {
    let mut timings = Vec::new();
    let mut c = Client::start(&["--log", "--pointer", mode.name()])?;
    let init = c.request(
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"mcp-check","version":"0"}}),
    )?;
    timings.push(timed("initialize", init.wall));
    let instr = init.result["instructions"].as_str().unwrap_or_default();
    println!(
        "initialize: {} ms, response {} bytes; instructions {} bytes, {} words (~{} tokens)",
        ms(init.wall),
        init.bytes,
        instr.len(),
        instr.split_whitespace().count(),
        instr.len().div_ceil(4)
    );
    c.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    let list = c.request("tools/list", json!({}))?;
    timings.push(timed("tools/list", list.wall));
    let tools_json = list.result.to_string();
    println!(
        "tools/list: {} ms, response line {} bytes, result {} bytes (~{} tokens), tools: {}",
        ms(list.wall),
        list.bytes,
        tools_json.len(),
        tools_json.len().div_ceil(4),
        list.result["tools"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect::<Vec<_>>().join(","))
            .unwrap_or_default()
    );
    Ok((c, timings))
}

/// `gap`: pause before each act, standing in for the agent's think time between calls.
pub fn run(notepad: bool, modes: &[Mode], gap: Duration) -> Result<(), String> {
    let modes = if modes.is_empty() { &[Mode::Off][..] } else { modes };
    let ts_before = tab_state();
    if notepad {
        println!("notepad TabState before: {} files, {} bytes", ts_before.0, ts_before.1);
    }
    let mut runs: Vec<(Mode, Vec<Timed>, Watch, Option<String>)> = Vec::new();
    let mut result = Ok(());
    for (i, &mode) in modes.iter().enumerate() {
        println!();
        println!("===== pointer {} =====", mode.name());
        let (mut c, mut timings) = start_client(mode)?;
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = watch(c.child.id(), stop.clone());
        let calc = calculator_flow(&mut c, &mut timings, gap);
        if let Err(e) = &calc {
            println!("[calculator] FAILED: {e}");
        }
        let note = if notepad && i == 0 {
            let worker = Worker::spawn(2000, 5000)?;
            notepad_flow(&mut c, &worker, &mut timings)
        } else {
            Ok(())
        };
        if let Err(e) = &note {
            println!("[notepad] FAILED: {e}");
        }
        c.stop();
        stop.store(true, Ordering::Relaxed);
        let w = watcher.join().unwrap_or_default();
        runs.push((mode, timings, w, pointer_summary()));
        result = result.and(calc).and(note);
        // The server log name has one-second resolution; keep runs in separate files.
        thread::sleep(Duration::from_millis(1100));
    }

    if notepad {
        let ts_after = tab_state();
        println!("notepad TabState after: {} files, {} bytes", ts_after.0, ts_after.1);
    }
    for (mode, timings, w, summary) in &runs {
        println!();
        println!(
            "== pointer {}: per-call wall time (request written -> response read) ==",
            mode.name()
        );
        for t in timings {
            let extra = t
                .header
                .as_ref()
                .map(|(e, p)| format!("   engine {e}{}", if p.is_empty() { String::new() } else { format!(", +ptr {p}") }))
                .unwrap_or_default();
            println!("  {:<34} {:>8} ms{extra}", t.name, ms(t.wall));
        }
        println!(
            "  watch: {} samples, foreground on a skyclimb window in {}, foreground changes {}, real cursor changes {}",
            w.samples, w.fg_ours, w.fg_changes, w.cursor_changes
        );
        if let Some(s) = summary.as_ref().filter(|s| !s.is_empty()) {
            println!("  server log (pointer):");
            print!("{s}");
        }
    }
    if runs.len() > 1 {
        println!();
        println!("== act wall time by pointer mode (ms) ==");
        print!("  {:<22}", "call");
        for (m, ..) in &runs {
            print!(" {:>10}", m.name());
        }
        println!();
        let names: Vec<&str> = runs[0].1.iter().filter(|t| t.header.is_some()).map(|t| t.name.as_str()).collect();
        for n in names {
            print!("  {n:<22}");
            for (_, timings, ..) in &runs {
                let v = timings.iter().find(|t| t.name == n).map_or("-".into(), |t| ms(t.wall));
                print!(" {v:>10}");
            }
            println!();
        }
    }
    result
}

fn calculator_flow(c: &mut Client, timings: &mut Vec<Timed>, gap: Duration) -> Result<(), String> {
    println!();
    println!("[calculator] launching");
    let target = apps::calculator();
    let launched = apps::launch(&target)?;
    thread::sleep(target.settle);
    let r = (|| -> Result<(), String> {
        let (text, err, wall) = c.tool("windows", json!({"filter":"calculatorapp"}))?;
        timings.push(timed("calc windows", wall));
        if err {
            return Err(text);
        }
        let w = single_window(&text)?;
        println!("windows ({} ms): {}", ms(wall), text.trim_end());

        let (outline, err, wall) = c.tool("snapshot", json!({"window":w}))?;
        timings.push(timed("calc snapshot", wall));
        if err {
            return Err(outline);
        }
        println!(
            "snapshot ({} ms): {} lines, {} bytes (~{} tokens)",
            ms(wall),
            outline.lines().count(),
            outline.len(),
            outline.len().div_ceil(4)
        );
        println!("{}", outline.trim_end());

        let mut display: Option<String> = None;
        for name in ["Two", "Plus", "Three", "Equals"] {
            let r = find_ref(&outline, "button", Some(name))?;
            thread::sleep(gap);
            let (diff, err, wall) = c.tool("act", json!({"window":w,"ref":r,"op":"click"}))?;
            timings.push(Timed {
                name: format!("act click {name}"),
                wall,
                header: header_times(&diff),
            });
            println!("--- act click {name} {r}: {} ms{}", ms(wall), if err { " (error)" } else { "" });
            println!("{}", diff.trim_end());
            for l in diff.lines() {
                if let Some(i) = l.find("text \"Display is") {
                    let q = &l[i + 6..];
                    display = Some(calculator_display(q.trim_matches('"')).to_string());
                }
            }
        }
        match display.as_deref() {
            Some("5") => {
                println!("[calculator] display from diffs: 5 (ok)");
                Ok(())
            }
            other => Err(format!("display from diffs is {other:?}, expected 5")),
        }
    })();
    let cr = launched.close(|_| {});
    println!("[calculator] closed: {}", cr.closed);
    r
}

fn notepad_flow(c: &mut Client, worker: &Worker, timings: &mut Vec<Timed>) -> Result<(), String> {
    println!();
    println!("[notepad] launching with a scratch file");
    let scratch = apps::Scratch::create("mcp").map_err(|e| e.to_string())?;
    let launched = match apps::launch(&apps::notepad().with_scratch(&scratch)) {
        Ok(l) => l,
        Err(e) => {
            scratch.remove();
            return Err(e);
        }
    };
    thread::sleep(Duration::from_millis(1000));
    let text = "skyclimb mcp-check 2 + 3 = 5";
    let h = launched.hwnd;
    let r = (|| -> Result<(), String> {
        let (wl, err, wall) = c.tool("windows", json!({"filter":scratch.stem}))?;
        timings.push(timed("notepad windows", wall));
        if err {
            return Err(wl);
        }
        let w = single_window(&wl)?;
        println!("windows ({} ms): 1 line, {w}", ms(wall));

        let (outline, err, wall) = c.tool("snapshot", json!({"window":w}))?;
        timings.push(timed("notepad snapshot", wall));
        if err {
            return Err(outline);
        }
        // Not printed: the window holds the owner's restored tabs.
        println!(
            "snapshot ({} ms): {} lines, {} bytes (~{} tokens) [content withheld]",
            ms(wall),
            outline.lines().count(),
            outline.len(),
            outline.len().div_ceil(4)
        );
        let target = find_ref(&outline, "document", None).or_else(|_| find_ref(&outline, "edit", None))?;

        let p = scratch.tab_prefix.clone();
        match worker.run(Duration::from_secs(10), move |u| u.notepad_tab_state(h, &p)) {
            Ok(Ok((_, true, true))) => {}
            other => return Err(format!("refusing to write: our tab is not the selected tab ({other:?})")),
        }
        let (diff, err, wall) = c.tool("act", json!({"window":w,"ref":target,"op":"set_value","value":text}))?;
        timings.push(Timed {
            name: format!("notepad act set_value ({target})"),
            wall,
            header: header_times(&diff),
        });
        let mut shown = 0;
        let mut withheld = 0;
        println!("--- act set_value {target}: {} ms{}", ms(wall), if err { " (error)" } else { "" });
        for (i, l) in diff.lines().enumerate() {
            if i == 0 || l.contains(&scratch.stem) || l.contains(text) {
                println!("{l}");
                shown += 1;
            } else {
                withheld += 1;
            }
        }
        println!("({shown} lines shown, {withheld} withheld)");
        let status = diff.lines().next().and_then(|h| h.split(' ').nth(2)).unwrap_or("");
        if status == "verified" {
            Ok(())
        } else {
            Err(format!("set_value status {status:?}, expected verified"))
        }
    })();
    let cl = mutate::finish_notepad(worker, launched, &scratch);
    println!(
        "[notepad] scratch tab closed: {}, window closed: {}, left open with {:?} other tab(s)",
        cl.tab_closed, cl.window_closed, cl.other_tabs
    );
    r
}

/// `dpi-check`: launches Calculator, puts it on the primary display if needed (without activating it) and
/// compares UIA BoundingRectangle values with GetWindowRect and the DWM frame bounds, which are always
/// physical. Prints rects of Calculator only.
pub fn dpi_run() -> Result<(), String> {
    println!("thread DPI awareness: {}", win32::thread_dpi_awareness());
    let prim = win32::primary_monitor().ok_or("no primary monitor")?;
    println!("primary monitor (as this process sees it): {:?} dpi {}", prim.rect, prim.dpi);
    let target = apps::calculator();
    let launched = apps::launch(&target)?;
    thread::sleep(target.settle);
    let h = launched.hwnd;
    let r = (|| -> Result<(), String> {
        let on = win32::monitor_of_window(h).ok_or("no monitor for window")?;
        if !on.primary {
            println!("calculator opened on a secondary monitor {:?}; moving it to the primary", on.rect);
            win32::move_window_no_activate(h, prim.rect[0] + 200, prim.rect[1] + 200);
            thread::sleep(Duration::from_millis(500));
        }
        let on = win32::monitor_of_window(h).ok_or("no monitor for window")?;
        println!("calculator monitor: {:?} dpi {} primary {}", on.rect, on.dpi, on.primary);
        let wr = win32::window_rect(h).ok_or("GetWindowRect failed")?;
        let fb = win32::frame_bounds(h).ok_or("DwmGetWindowAttribute failed")?;
        let worker = Worker::spawn(2000, 5000)?;
        let limits = Limits {
            node_budget: 5000,
            deadline: Duration::from_millis(3000),
        };
        let acq = worker
            .run(Duration::from_secs(10), move |u| u.acquire(h, Strategy::Subtree, limits))
            .map_err(|e| format!("UIA job: {e:?}"))??;
        let root = acq.nodes.first().ok_or("empty read")?.rect;
        let two = acq
            .nodes
            .iter()
            .find(|n| n.control_type == 50000 && n.name == "Two")
            .map(|n| n.rect)
            .ok_or("no Two button")?;
        let size = |r: [i32; 4]| (r[2] - r[0], r[3] - r[1]);
        println!("GetWindowRect          {wr:?} size {:?}", size(wr));
        println!("DWM extended frame     {fb:?} size {:?}", size(fb));
        println!("UIA root rect          {root:?} size {:?}", size(root));
        println!("UIA button Two rect    {two:?} size {:?}", size(two));
        let inside = two[0] >= fb[0] && two[1] >= fb[1] && two[2] <= fb[2] && two[3] <= fb[3];
        let (cx, cy) = ((two[0] + two[2]) / 2, (two[1] + two[3]) / 2);
        let under = win32::root_window_at_physical(cx, cy);
        println!("Two rect inside the physical frame bounds: {inside}");
        // Calculator opens without activation, so another window may cover it; then this proves nothing.
        println!(
            "top-level window at Two's centre taken as a physical point is our calculator: {}",
            under == h
        );
        let ratio = size(root).0 as f64 / size(fb).0.max(1) as f64;
        println!("UIA root width / physical frame width = {ratio:.3}");
        Ok(())
    })();
    let c = launched.close(|_| {});
    println!("calculator closed: {}", c.closed);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_refs() {
        let o = "w1 r1 \"Calc\"\ne1 window \"Calc\"\n  e7 button \"Two\"\n  e8 button \"Twofold\"\n  e9 document = \"x\"\n";
        assert_eq!(find_ref(o, "button", Some("Two")), Ok("e7".into()));
        assert_eq!(find_ref(o, "document", None), Ok("e9".into()));
        assert!(find_ref(o, "edit", None).is_err());
    }

    #[test]
    fn reads_act_header() {
        let h = header_times("w1 r4\u{2192}r5 dispatched 108ms +ptr 140ms\n~ e3 text \"x\"");
        assert_eq!(h, Some(("108ms".into(), "140ms".into())));
        let h = header_times("w1 r4\u{2192}r5 verified 12ms\n");
        assert_eq!(h, Some(("12ms".into(), String::new())));
    }
}
