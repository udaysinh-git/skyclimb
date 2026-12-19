//! `mcp-check`: speaks MCP over stdio to a child `skyclimb serve`, the way Claude Code would, and
//! drives only windows this command launched: Calculator, Character Map, the crate's own test window
//! and, only with `--notepad`, a Notepad scratch tab.
//!
//! With `--pointer a,b,c` the Calculator flow runs once per pointer mode, each against a fresh server and
//! a fresh Calculator, while a sampler checks that the real pointer and the foreground window are left alone.
//!
//! Notepad restores the owner's session into new windows, so Notepad output is filtered: only
//! lines that mention our scratch file or the text we wrote are printed, the rest are counted.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `mcp-check --in-process`: every server this check starts runs UI Automation on a thread.
static IN_PROCESS: AtomicBool = AtomicBool::new(false);

/// Live cases a flow did not run, with why. Printed in the summary; in an unlocked session any of
/// them fails the run, so a skip can never pass for a pass.
static SKIPPED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Records a live case that did not run.
pub fn skip(why: impl Into<String>) {
    let why = why.into();
    println!("  [SKIPPED] {why}");
    SKIPPED.lock().unwrap_or_else(|e| e.into_inner()).push(why);
}
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "check_bind.rs"]
mod bind;
#[path = "check_dino.rs"]
pub(crate) mod dino;
#[path = "check_extras.rs"]
mod extras;
#[path = "check_features.rs"]
mod features;
#[path = "check_gesture.rs"]
mod gesture;
#[path = "check_guide.rs"]
mod guide;
#[path = "check_hang.rs"]
mod hang;
#[path = "check_reflex.rs"]
mod reflex;
#[path = "check_safety.rs"]
mod safety;
#[path = "check_screen.rs"]
mod screen;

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

/// This run's pairing secret, made once and set for every pipe message the checks send.
pub fn check_pair() -> String {
    static PAIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PAIR.get_or_init(|| {
        let s = crate::sys::win32::random_hex32();
        crate::sys::pipe::set_pair(Some(s.clone()));
        s
    })
    .clone()
}

/// Ends the engine's stop the way the pop-up does: `resume` naming the stop it ends.
pub fn resume(pipe_name: &str) -> Result<String, String> {
    let status = crate::sys::pipe::send(pipe_name, "status")?;
    let g = status
        .split_whitespace()
        .skip_while(|w| *w != "stopped")
        .nth(1)
        .unwrap_or("g0")
        .to_string();
    crate::sys::pipe::send(pipe_name, &format!("resume {g}"))
}

impl Client {
    fn start(exe: &Path, args: &[&str]) -> Result<Client, String> {
        Client::start_env(exe, args, &[])
    }

    /// `start` with extra environment variables for the server.
    fn start_env(exe: &Path, args: &[&str], env: &[(&str, &std::ffi::OsStr)]) -> Result<Client, String> {
        // Every test server is paired with this run, the way the pop-up pairs with its engine: the
        // secret goes in the environment, never on the command line, and every pipe message carries it.
        let pair = check_pair();
        let mut child = Command::new(exe)
            .arg("serve")
            .env("SKYCLIMB_PAIR", &pair)
            .envs(env.iter().copied())
            .args(args)
            .args(IN_PROCESS.load(Ordering::Relaxed).then_some("--in-process"))
            .env_remove("SKYCLIMB_POINTER")
            .env_remove("SKYCLIMB_APPROVALS")
            .env_remove("SKYCLIMB_MODE")
            .env_remove("SKYCLIMB_STOP_KEY")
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

/// The ref of the one password field in an outline. Its name is never shown, only the role and mark.
pub(crate) fn password_ref(outline: &str) -> Result<String, String> {
    let hits: Vec<&str> = outline
        .lines()
        .filter_map(|l| {
            let (r, rest) = l.trim_start().split_once(' ')?;
            (r.starts_with('e') && rest.starts_with("edit") && rest.contains("[password]")).then_some(r)
        })
        .collect();
    match hits.as_slice() {
        [r] => Ok(r.to_string()),
        [] => Err("no password field line".into()),
        many => Err(format!("{} password field lines", many.len())),
    }
}

/// Approval requests the server sent on its control pipe (`approval` events), as the pop-up gets them.
pub(crate) struct Approvals {
    seen: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
}

impl Approvals {
    pub(crate) fn start(pipe_name: &str) -> Result<Approvals, String> {
        let rx = crate::sys::pipe::subscribe(pipe_name, "guide subscribe")?;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let v = seen.clone();
        thread::spawn(move || {
            while let Ok(l) = rx.recv() {
                let Ok(j) = serde_json::from_str::<Value>(&l) else { continue };
                if matches!(j["event"].as_str(), Some("approval" | "approval_done"))
                    && let Ok(mut v) = v.lock()
                {
                    v.push(j);
                }
            }
        });
        Ok(Approvals { seen })
    }

    /// The `approval` event for request `id` (waits up to 2 s for it).
    pub(crate) fn event(&self, id: &str) -> Option<Value> {
        let t = Instant::now();
        loop {
            let hit = self
                .seen
                .lock()
                .ok()
                .and_then(|v| v.iter().find(|e| e["event"] == "approval" && e["id"].as_str() == Some(id)).cloned());
            if hit.is_some() || t.elapsed() > Duration::from_secs(2) {
                return hit;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether an `approval_done` event with `state` arrived for `id` (waits up to 2 s).
    pub(crate) fn done(&self, id: &str, state: &str) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(2) {
            let hit = self.seen.lock().is_ok_and(|v| {
                v.iter()
                    .any(|e| e["event"] == "approval_done" && e["id"].as_str() == Some(id) && e["state"].as_str() == Some(state))
            });
            if hit {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Approves `id` the way the pop-up does: with the request's nonce from its event.
    pub(crate) fn approve(&self, pipe_name: &str, id: &str) -> Result<String, String> {
        let nonce = self
            .event(id)
            .and_then(|e| e["nonce"].as_str().map(String::from))
            .ok_or_else(|| format!("no approval event for {id}"))?;
        let r = crate::sys::pipe::send(pipe_name, &format!("approve {id} {nonce}"))?;
        println!("pipe approve {id} (with nonce): {r}");
        Ok(r)
    }
}

/// Where a test window goes: on the secondary monitor at x=2560 when there is one, `dx` to the right
/// of the first window's place.
pub(crate) fn spot(dx: i32) -> (i32, i32) {
    let mons = skyclimb_overlay::diag::monitors();
    match mons.iter().find(|m| m.rect.left == 2560) {
        Some(m) => (m.rect.left + 60 + dx, m.rect.top + 80),
        None => (60 + dx, 60),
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

/// The newest `runs/*-serve.jsonl` (written by a child started with `--log`).
fn newest_serve_log() -> Option<PathBuf> {
    std::fs::read_dir("runs")
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with("-serve.jsonl"))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

/// Pointer lines of one server log.
fn pointer_summary(log: Option<&Path>) -> Option<String> {
    let text = std::fs::read_to_string(log?).ok()?;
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

fn start_client(exe: &Path, mode: Mode, quiet: bool) -> Result<(Client, Vec<Timed>), String> {
    let mut timings = Vec::new();
    let mut c = Client::start(exe, &["--log", "--pointer", mode.name()])?;
    let init = c.request(
        "initialize",
        json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"mcp-check","version":"0"}}),
    )?;
    timings.push(timed("initialize", init.wall));
    let instr = init.result["instructions"].as_str().unwrap_or_default();
    c.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
    let list = c.request("tools/list", json!({}))?;
    timings.push(timed("tools/list", list.wall));
    if quiet {
        return Ok((c, timings));
    }
    println!(
        "initialize: {} ms, response {} bytes; instructions {} bytes, {} words (~{} tokens)",
        ms(init.wall),
        init.bytes,
        instr.len(),
        instr.split_whitespace().count(),
        instr.len().div_ceil(4)
    );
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
    if let Some(tools) = list.result["tools"].as_array() {
        for t in tools {
            println!("  {:<9} {:>4} bytes", t["name"].as_str().unwrap_or("?"), t.to_string().len());
        }
    }
    Ok((c, timings))
}

pub struct Opts {
    pub notepad: bool,
    pub modes: Vec<Mode>,
    pub gap: Duration,
    /// Another skyclimb.exe whose `act` is timed on the same flows, for before/after numbers.
    pub baseline: Option<PathBuf>,
    /// calc, charmap, testwin, features, hang, extras, guide (default: all).
    pub flows: Vec<String>,
    /// Start every server with `--in-process`.
    pub in_process: bool,
}

/// `gap`: pause before each act, standing in for the agent's think time between calls.
pub fn run(o: Opts) -> Result<(), String> {
    let modes = if o.modes.is_empty() { vec![Mode::Off] } else { o.modes.clone() };
    IN_PROCESS.store(o.in_process, Ordering::Relaxed);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let want = |f: &str| o.flows.is_empty() || o.flows.iter().any(|x| x == f);
    let ts_before = tab_state();
    // The window that was in front, put back at the end where Windows allows (only its handle is
    // kept; nothing of it is read).
    let fg_before = win32::foreground();
    if o.notepad {
        println!("notepad TabState before: {} files, {} bytes", ts_before.0, ts_before.1);
    }
    let mut runs: Vec<(Mode, Vec<Timed>, Watch, Option<String>)> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for (i, &mode) in modes.iter().enumerate() {
        println!();
        println!("===== pointer {} =====", mode.name());
        let (mut c, mut timings) = start_client(&exe, mode, false)?;
        // This server's own log (a baseline server started later writes another one).
        let log = newest_serve_log();
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = watch(c.child.id(), stop.clone());
        let first = i == 0;
        let base = if first { o.baseline.as_deref() } else { None };
        let mut flows: Vec<(&str, Result<(), String>)> = Vec::new();
        if want("calc") {
            flows.push(("calculator", calculator_flow(&mut c, &mut timings, o.gap, base)));
        }
        if first && want("charmap") {
            flows.push(("charmap", charmap_flow(&mut c, &mut timings)));
        }
        if first && want("testwin") {
            flows.push(("testwin", testwin_flow(&mut c, &mut timings, base)));
        }
        if first && want("features") {
            flows.push(("features", features::run(&exe)));
        }
        if first && want("hang") {
            flows.push(("hang", hang::run(&exe, o.in_process)));
        }
        if first && want("extras") {
            flows.push(("extras", extras::run(&exe)));
        }
        if first && want("guide") {
            flows.push(("guide", guide::run(&exe)));
        }
        if first && want("safety") {
            flows.push(("safety", safety::run(&exe)));
        }
        if first && want("bind") {
            flows.push(("bind", bind::run(&exe)));
        }
        // The screen store: only when asked by name (its capture threads watch the test window).
        if first && o.flows.iter().any(|x| x == "screen") {
            flows.push(("screen", screen::run(&exe)));
        }
        // Reflex programs act on the arena on their own: only when asked by name.
        if first && o.flows.iter().any(|x| x == "reflex") {
            flows.push(("reflex", reflex::run(&exe)));
        }
        // The runner rule on the dino stand-in: about a minute per seed, only when asked by name.
        if first && o.flows.iter().any(|x| x == "dino") {
            flows.push(("dino", dino::run(&exe)));
        }
        if first && o.flows.iter().any(|x| x == "chrome-dino") {
            flows.push(("chrome-dino", dino::run_chrome(&exe)));
        }
        // Moves the real pointer: only when asked by name.
        if first && o.flows.iter().any(|x| x == "gesture") {
            flows.push(("gesture", gesture::run(&exe)));
        }
        if first && o.notepad {
            let worker = Worker::spawn(2000, 5000)?;
            flows.push(("notepad", notepad_flow(&mut c, &worker, &mut timings)));
        }
        for (name, r) in &flows {
            if let Err(e) = r {
                println!("[{name}] FAILED: {e}");
                failures.push(format!("{name}: {e}"));
            }
        }
        c.stop();
        stop.store(true, Ordering::Relaxed);
        let w = watcher.join().unwrap_or_default();
        runs.push((mode, timings, w, pointer_summary(log.as_deref())));
        // The server log name has one-second resolution; keep runs in separate files.
        thread::sleep(Duration::from_millis(1100));
    }

    if o.notepad {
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
            println!("  {:<44} {:>8} ms{extra}", t.name, ms(t.wall));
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
    if fg_before != 0 && win32::foreground() != fg_before && win32::is_window(fg_before) && !win32::session_locked() {
        let r = skyclimb_winops::focus(fg_before);
        println!(
            "\nforeground put back: {}",
            if win32::foreground() == fg_before {
                "yes".to_string()
            } else {
                format!("no ({:?})", r.status)
            }
        );
    }
    let skipped = std::mem::take(&mut *SKIPPED.lock().unwrap_or_else(|e| e.into_inner()));
    let locked = win32::session_locked();
    println!(
        "\n== summary: {} flow(s) failed, {} live case(s) skipped{} ==",
        failures.len(),
        skipped.len(),
        if locked { " (session locked)" } else { "" }
    );
    for s in &skipped {
        println!("  SKIPPED {s}");
    }
    if !failures.is_empty() {
        Err(format!("{} flow(s) failed: {}", failures.len(), failures.join("; ")))
    } else if !skipped.is_empty() && !locked {
        Err(format!(
            "{} live case(s) skipped in an unlocked session: {}",
            skipped.len(),
            skipped.join("; ")
        ))
    } else {
        Ok(())
    }
}

/// Per-step records of the newest batch in the newest server log: (step, kind, status, ms, full, part, refresh).
fn last_batch_steps() -> Vec<(u64, String, String, f64, u64, u64, u64)> {
    let Some(newest) = newest_serve_log() else {
        return Vec::new();
    };
    let text = std::fs::read_to_string(newest).unwrap_or_default();
    let recs: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let Some(end) = recs.iter().rposition(|v| v["op"] == "batch") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in recs[..end].iter().rev() {
        if v["op"] != "batch_step" {
            break;
        }
        out.push((
            v["step"].as_u64().unwrap_or(0),
            v["kind"].as_str().unwrap_or("?").to_string(),
            v["status"].as_str().unwrap_or("?").to_string(),
            v["us"].as_f64().unwrap_or(0.0) / 1000.0,
            v["full_reads"].as_u64().unwrap_or(0),
            v["part_reads"].as_u64().unwrap_or(0),
            v["refreshes"].as_u64().unwrap_or(0),
        ));
    }
    out.reverse();
    if let Some(b) = recs.get(end) {
        let reused = b["final_read_reused"].as_bool().unwrap_or(false);
        out.push((
            0,
            if reused { "final read (reused)" } else { "final read" }.into(),
            String::new(),
            b["final_read_us"].as_f64().unwrap_or(0.0) / 1000.0,
            1,
            0,
            0,
        ));
    }
    out
}

fn print_step_times() {
    for (step, kind, status, t, full, part, refresh) in last_batch_steps() {
        if step == 0 {
            println!("    {kind:<20} {t:>7.1} ms");
        } else {
            println!("    step {step:<2} {kind:<9} {status:<10} {t:>7.1} ms   reads: full {full}, part {part}, element {refresh}");
        }
    }
}

/// One batch call, printed and timed. Returns the result text.
fn run_batch(c: &mut Client, timings: &mut Vec<Timed>, name: &str, w: &str, steps: Value, show_steps: bool) -> Result<String, String> {
    let (text, err, wall) = c.tool("batch", json!({"window":w,"steps":steps}))?;
    timings.push(timed(name, wall));
    println!("--- batch {name}: {} ms{}", ms(wall), if err { " (error)" } else { "" });
    println!("{}", text.trim_end());
    if show_steps && !err {
        print_step_times();
    }
    if err { Err(text) } else { Ok(text) }
}

fn expect_ok(problems: &mut Vec<String>, name: &str, text: &str, want: &str) {
    if !text.lines().next().unwrap_or("").starts_with(want) {
        problems.push(format!("{name}: expected {want}"));
    }
}

fn headline(text: &str) -> &str {
    text.lines().next().unwrap_or("").split(' ').next().unwrap_or("")
}

/// The calculator flow: one batch of six clicks and an assert, then the same six clicks as acts,
/// then (with `baseline`) the six acts again through the other build.
fn calculator_flow(c: &mut Client, timings: &mut Vec<Timed>, gap: Duration, baseline: Option<&Path>) -> Result<(), String> {
    println!();
    if win32::session_locked() {
        return Err(
            "not run: the session is locked, and UWP apps such as Calculator get no window content \
                    then; run again unlocked"
                .into(),
        );
    }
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
        const KEYS: [&str; 6] = ["Four", "Two", "Plus", "One", "Seven", "Equals"];
        let refs = KEYS
            .iter()
            .map(|n| find_ref(&outline, "button", Some(n)))
            .collect::<Result<Vec<_>, _>>()?;
        let mut steps: Vec<Value> = refs.iter().map(|r| json!({"op":"click","ref":r})).collect();
        steps.push(json!({"op":"assert","that":{"text":"Display is 59"}}));
        let text = run_batch(c, timings, "calc batch: 4 2 + 1 7 = assert 59", &w, Value::Array(steps), true)?;
        let batch_ok = headline(&text) == "VERIFIED";
        let batch_wall = timings.last().map(|t| t.wall).unwrap_or_default();

        let mut act_total = Duration::ZERO;
        let mut display = None;
        for (name, r) in KEYS.iter().zip(&refs) {
            thread::sleep(gap);
            let (diff, err, wall) = c.tool("act", json!({"window":w,"ref":r,"op":"click"}))?;
            act_total += wall;
            timings.push(Timed {
                name: format!("act click {name}"),
                wall,
                header: header_times(&diff),
            });
            println!("--- act click {name} {r}: {} ms{}", ms(wall), if err { " (error)" } else { "" });
            println!("{}", diff.trim_end());
            for l in diff.lines() {
                if let Some(i) = l.find("text \"Display is") {
                    display = Some(calculator_display(l[i + 6..].trim_matches('"')).to_string());
                }
            }
        }
        println!(
            "[calculator] batch {} ms vs six acts {} ms ({:.1}x)",
            ms(batch_wall),
            ms(act_total),
            act_total.as_secs_f64() / batch_wall.as_secs_f64().max(1e-6)
        );
        if let Some(exe) = baseline {
            println!("[calculator] baseline build {}: same six clicks as acts", exe.display());
            let (mut b, _) = start_client(exe, Mode::Off, true)?;
            let r = (|| -> Result<(), String> {
                let (text, _, _) = b.tool("windows", json!({"filter":"calculatorapp"}))?;
                let bw = single_window(&text)?;
                let (outline, _, _) = b.tool("snapshot", json!({"window":bw}))?;
                let mut total = Duration::ZERO;
                for n in KEYS {
                    let r = find_ref(&outline, "button", Some(n))?;
                    let (diff, _, wall) = b.tool("act", json!({"window":bw,"ref":r,"op":"click"}))?;
                    total += wall;
                    timings.push(Timed {
                        name: format!("baseline act click {n}"),
                        wall,
                        header: header_times(&diff),
                    });
                }
                println!("[calculator] baseline six acts {} ms", ms(total));
                Ok(())
            })();
            b.stop();
            r?;
        }
        match (batch_ok, display.as_deref()) {
            (true, Some("59")) => {
                println!("[calculator] batch VERIFIED, display after the acts: 59 (ok)");
                Ok(())
            }
            other => Err(format!(
                "batch verified {}, display from act diffs {:?}, expected 59",
                other.0, other.1
            )),
        }
    })();
    let cr = launched.close(|_| {});
    println!("[calculator] closed: {}", cr.closed);
    r
}

/// Character Map (stock Win32): a batch that opens the advanced view and acts on controls that do not
/// exist when it is sent, then closes the view again. No snapshot: `find` gives the one ref it needs.
fn charmap_flow(c: &mut Client, timings: &mut Vec<Timed>) -> Result<(), String> {
    println!();
    println!("[charmap] launching");
    let target = apps::charmap();
    let launched = apps::launch(&target)?;
    thread::sleep(target.settle);
    let r = (|| -> Result<(), String> {
        let (text, err, _) = c.tool("windows", json!({"filter":"charmap.exe"}))?;
        if err {
            return Err(text);
        }
        let w = single_window(&text)?;
        let (found, _, wall) = c.tool("find", json!({"window":w,"name":"advanced"}))?;
        timings.push(timed("charmap find", wall));
        println!("--- find name \"advanced\": {} ms\n{}", ms(wall), found.trim_end());
        let text = run_batch(
            c,
            timings,
            "charmap: advanced view, late-bound edit",
            &w,
            json!([
                {"op":"check","target":{"role":"checkbox","name":"Advanced view"}},
                {"op":"set","target":{"role":"edit","name":"Go to Unicode"},"value":"03A9"},
                {"op":"wait","until":{"text":"U+03A9"}},
                {"op":"uncheck","target":{"role":"checkbox","name":"Advanced view"},"expect":{"gone":{"role":"edit","name":"Go to Unicode"}}}
            ]),
            true,
        )?;
        if headline(&text) == "VERIFIED" {
            Ok(())
        } else {
            Err("charmap batch not VERIFIED".into())
        }
    })();
    let cr = launched.close(|_| {});
    println!("[charmap] closed: {}", cr.closed);
    r
}

/// The test window (`skyclimb test-window`, launched here): an owned modal dialog flow, then each stop
/// condition. With `baseline`, also times a few acts against both builds.
fn testwin_flow(c: &mut Client, timings: &mut Vec<Timed>, baseline: Option<&Path>) -> Result<(), String> {
    println!();
    println!("[testwin] launching");
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let at = spot(0);
    let mut child = Command::new(&exe)
        .arg("test-window")
        .args(["--at", &format!("{},{}", at.0, at.1)])
        .spawn()
        .map_err(|e| format!("spawn test-window: {e}"))?;
    let pid = child.id();
    let start = Instant::now();
    let mut hwnd = 0;
    while hwnd == 0 && start.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(50));
        hwnd = win32::top_level_windows()
            .into_iter()
            .find(|&h| {
                win32::window_pid(h) == pid
                    && win32::class_name(h) == crate::sys::testwin::MAIN_CLASS
                    && win32::title(h) == crate::sys::testwin::TITLE
                    && win32::info(h).visible
            })
            .unwrap_or(0);
    }
    let r = (|| -> Result<(), String> {
        if hwnd == 0 {
            return Err("test window did not appear".into());
        }
        let (text, err, _) = c.tool("windows", json!({"filter":crate::sys::testwin::TITLE}))?;
        if err {
            return Err(text);
        }
        let w = single_window(&text)?;
        let mut problems = Vec::new();

        // Owned modal dialog: nothing of it exists when the batch is sent.
        let t = run_batch(
            c,
            timings,
            "testwin: Save As dialog flow",
            &w,
            json!([
                {"op":"click","target":{"role":"button","name":"Open dialog"},"expect":{"dialog":"Save As"}},
                {"op":"set","target":{"role":"edit","name":"File name","within":"Save As"},"value":"Q4.pdf"},
                {"op":"click","target":{"role":"button","name":"OK","within":"Save As"},"expect":{"dialog":"Save As","gone":true}},
                {"op":"assert","that":{"text":"Saved Q4.pdf"}}
            ]),
            true,
        )?;
        expect_ok(&mut problems, "dialog flow", &t, "VERIFIED");
        let t = run_batch(
            c,
            timings,
            "testwin: late-bound button",
            &w,
            json!([
                {"op":"click","target":{"name":"Show later"}},
                {"op":"click","target":{"role":"button","name":"Late"},"expect":{"text":"Late clicked"}}
            ]),
            true,
        )?;
        expect_ok(&mut problems, "late-bound", &t, "VERIFIED");
        let t = run_batch(
            c,
            timings,
            "testwin: check, already checked, uncheck",
            &w,
            json!([
                {"op":"check","target":{"name":"Remember"}},
                {"op":"check","target":{"name":"Remember"}},
                {"op":"uncheck","target":{"name":"Remember"}}
            ]),
            false,
        )?;
        expect_ok(&mut problems, "check/uncheck", &t, "VERIFIED");
        let t = run_batch(
            c,
            timings,
            "testwin: stop on ambiguity",
            &w,
            json!([{"op":"click","target":{"name":"Dup"}}]),
            false,
        )?;
        expect_ok(&mut problems, "ambiguity", &t, "STOPPED 0/1 at step 1: ambiguous");
        let t = run_batch(
            c,
            timings,
            "testwin: stop on not_found",
            &w,
            json!([{"op":"click","target":{"name":"Nope"},"timeout_ms":300},{"op":"click","target":{"name":"Dup"}}]),
            false,
        )?;
        expect_ok(&mut problems, "not_found", &t, "STOPPED 0/2 at step 1: not_found");
        let t = run_batch(
            c,
            timings,
            "testwin: stop on unexpected dialog",
            &w,
            json!([{"op":"click","target":{"name":"Confirm"}},{"op":"check","target":{"name":"Remember"}}]),
            false,
        )?;
        expect_ok(&mut problems, "unexpected dialog", &t, "STOPPED 1/2 at step 2: unexpected_dialog");
        let t = run_batch(
            c,
            timings,
            "testwin: answer the dialog",
            &w,
            json!([{"op":"click","target":{"name":"No","within":"Confirm"},"expect":{"dialog":"Confirm","gone":true}}]),
            false,
        )?;
        expect_ok(&mut problems, "answer dialog", &t, "VERIFIED");
        let t = run_batch(
            c,
            timings,
            "testwin: stop on unmet expect",
            &w,
            json!([{"op":"click","target":{"name":"Show later"},"expect":{"text":"never shown"},"timeout_ms":250},{"op":"click","target":{"name":"Late"}}]),
            false,
        )?;
        expect_ok(&mut problems, "unmet expect", &t, "STOPPED 0/2 at step 1");
        let t = run_batch(
            c,
            timings,
            "testwin: stop on wait timeout",
            &w,
            json!([{"op":"wait","until":{"text":"never shown"},"timeout_ms":200}]),
            false,
        )?;
        expect_ok(&mut problems, "wait timeout", &t, "STOPPED 0/1 at step 1: wait timed out");
        let (t, err, _) = c.tool(
            "batch",
            json!({"window":w,"steps":vec![json!({"op":"click","target":{"name":"Late"}}); 17]}),
        )?;
        println!("--- batch with 17 steps: {}{}", t.trim_end(), if err { " (error)" } else { "" });
        if !err {
            problems.push("17 steps were accepted".into());
        }
        let (t, err, _) = c.tool(
            "batch",
            json!({"window":w,"timeout_ms":150,"steps":[{"op":"wait","until":{"text":"never shown"}},{"op":"click","target":{"name":"Late"}}]}),
        )?;
        println!("--- batch with timeout_ms 150:\n{}", t.trim_end());
        if err || !t.starts_with("STOPPED") {
            problems.push("batch time limit did not stop".into());
        }

        // find, and act on the same window with this build and the baseline.
        let (found, _, wall) = c.tool("find", json!({"window":w,"role":"button","name":"dup"}))?;
        println!("--- find button \"dup\": {} ms\n{}", ms(wall), found.trim_end());
        let (outline, _, _) = c.tool("snapshot", json!({"window":w}))?;
        // Six clicks by ref and an assert, the shape of the Calculator case: one batch, then six acts.
        let six = |outline: &str| -> Result<Vec<(String, String, &'static str)>, String> {
            let dups: Vec<String> = outline
                .lines()
                .filter(|l| l.trim_start().contains(" button \"Dup\""))
                .filter_map(|l| l.split_whitespace().next().map(str::to_string))
                .collect();
            let late = find_ref(outline, "button", Some("Late"))?;
            let remember = find_ref(outline, "checkbox", Some("Remember"))?;
            let search = find_ref(outline, "edit", Some("Search:"))?;
            let subject = find_ref(outline, "edit", Some("Subject:"))?;
            let [d1, d2] = dups.as_slice() else {
                return Err("expected two Dup buttons".into());
            };
            Ok(vec![
                ("click Dup 1".into(), d1.clone(), "click"),
                ("click Dup 2".into(), d2.clone(), "click"),
                ("click Late".into(), late.clone(), "click"),
                ("click Dup 1".into(), d1.clone(), "click"),
                ("click Dup 2".into(), d2.clone(), "click"),
                ("click Late".into(), late, "click"),
                ("toggle Remember".into(), remember.clone(), "toggle"),
                ("toggle Remember".into(), remember, "toggle"),
                ("press enter in Search".into(), search, "press:enter"),
                ("type into Subject".into(), subject, "type:latency check"),
            ])
        };
        let plan = six(&outline)?;
        let mut steps: Vec<Value> = plan[..6].iter().map(|(_, r, _)| json!({"op":"click","ref":r})).collect();
        steps.push(json!({"op":"assert","that":{"text":"Late clicked"}}));
        let t = run_batch(c, timings, "testwin: six clicks by ref + assert", &w, Value::Array(steps), true)?;
        expect_ok(&mut problems, "six clicks", &t, "VERIFIED");
        let batch_wall = timings.last().map(|t| t.wall).unwrap_or_default();
        let mut acts = |c: &mut Client, who: &str, w: &str, plan: &[(String, String, &str)]| -> Result<Duration, String> {
            let mut six_total = Duration::ZERO;
            for (k, (what, r, op)) in plan.iter().enumerate() {
                let args = match op.split_once(':') {
                    Some((op, value)) => json!({"window":w,"ref":r,"op":op,"value":value}),
                    None => json!({"window":w,"ref":r,"op":op}),
                };
                let (diff, _, wall) = c.tool("act", args)?;
                if k < 6 {
                    six_total += wall;
                }
                let head = diff.lines().next().unwrap_or("").to_string();
                println!("  {who:<8} act {what:<16} {:>7} ms  {head}", ms(wall));
                timings.push(Timed {
                    name: format!("testwin {who} act {what}"),
                    wall,
                    header: header_times(&diff),
                });
            }
            Ok(six_total)
        };
        println!("--- acts on the test window");
        let this_six = acts(c, "this", &w, &plan)?;
        // Empty Subject again, so the baseline types into the same state.
        if let Some((_, subject, _)) = plan.iter().find(|p| p.0 == "type into Subject") {
            let (t, _, _) = c.tool("batch", json!({"window":w,"steps":[{"op":"set","ref":subject,"value":""}]}))?;
            println!("  cleared Subject: {}", t.lines().next().unwrap_or(""));
        }
        println!(
            "[testwin] six clicks: batch {} ms vs six acts {} ms ({:.1}x)",
            ms(batch_wall),
            ms(this_six),
            this_six.as_secs_f64() / batch_wall.as_secs_f64().max(1e-6)
        );
        if let Some(exe) = baseline {
            let (mut b, _) = start_client(exe, Mode::Off, true)?;
            let mut base_batch = Vec::new();
            let r = (|| -> Result<Duration, String> {
                let (text, _, _) = b.tool("windows", json!({"filter":crate::sys::testwin::TITLE}))?;
                let bw = single_window(&text)?;
                let (outline, _, _) = b.tool("snapshot", json!({"window":bw}))?;
                let plan = six(&outline)?;
                let mut steps: Vec<Value> = plan[..6].iter().map(|(_, r, _)| json!({"op":"click","ref":r})).collect();
                steps.push(json!({"op":"assert","that":{"text":"Late clicked"}}));
                run_batch(
                    &mut b,
                    &mut base_batch,
                    "testwin: baseline six clicks by ref + assert",
                    &bw,
                    Value::Array(steps),
                    true,
                )?;
                acts(&mut b, "baseline", &bw, &plan)
            })();
            b.stop();
            timings.extend(base_batch);
            println!("[testwin] baseline build: six acts {} ms", ms(r?));
        }
        if problems.is_empty() { Ok(()) } else { Err(problems.join("; ")) }
    })();
    // Close what we opened: WM_CLOSE first, then make sure the helper process is gone.
    if hwnd != 0 {
        win32::post_close(hwnd);
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(3) {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let closed = matches!(child.try_wait(), Ok(Some(_)));
    if !closed {
        let _ = child.kill();
    }
    println!("[testwin] closed: {closed}");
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

/// `guide-demo`: a guide on the test window for a person to follow.
pub fn guide_demo() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    guide::demo(&exe)
}

/// `test-probe`: reads or plays the user's part on a test window (see `guide::probe`).
pub fn test_probe(args: &[String]) -> Result<(), String> {
    guide::probe(args)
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
