//! `mcp-check --only guide`: guides and previews over real MCP stdio against the crate's test window in
//! guide layout (File and View menus, an Export dialog, a disabled Apply, scroll lists).
//!
//! The user's part is simulated: this process makes UI Automation pattern calls (Invoke, Toggle,
//! SelectionItem) on the test window it launched, the way a click would end, and labels each one
//! "simulated user". No synthetic input is sent. Guide events are read from the server's control pipe
//! (`guide subscribe`) and their timestamps compared with the moment of each simulated action. The server
//! runs with `SKYCLIMB_GUIDE_CONFINE=1`, so it draws only around the test window.

use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::features::{TestWin, call, init, want};
use super::{Client, find_ref};
use crate::sys::uia::{self, Dispatch, Limits, Pattern};
use crate::sys::{pipe, win32};

const TITLE: &str = "skyclimb guide test window";
const BUTTON: i32 = 50000;
const CHECKBOX: i32 = 50002;
const LIST_ITEM: i32 = 50007;
const COMBO: i32 = 50003;

fn spot() -> (i32, i32) {
    super::spot(0)
}

/// `skyclimb guide-demo`: opens the test window in guide layout and runs a guide the owner follows by
/// hand (File, Export..., PDF, Save), printing each event. Ends when the guide finishes or stops (Esc
/// twice), or after five minutes.
pub fn demo(exe: &Path) -> Result<(), String> {
    let at = spot();
    let t = TestWin::spawn_with(exe, TITLE, at, &["--guide", "--topmost"])?;
    let pipe_name = format!("skyclimb-guide-demo-{}", std::process::id());
    let r = (|| -> Result<(), String> {
        let mut c = Client::start(exe, &["--pointer", "glide", "--test-control", "--control-pipe", &pipe_name])?;
        let r = (|| -> Result<(), String> {
            init(&mut c, false)?;
            let ev = Events::start(&pipe_name)?;
            let (tw, _, _) = c.tool("windows", json!({"filter":TITLE}))?;
            let w = tw
                .lines()
                .find(|l| l.contains(TITLE))
                .and_then(|l| l.split(' ').next())
                .ok_or("test window not listed")?
                .to_string();
            let (o, _, _) = c.tool("snapshot", json!({"window":w}))?;
            let file = find_ref(&o, "button", Some("File"))?;
            let (s, _, _) = c.tool(
                "batch",
                json!({"window":w,"mode":"guide","steps":[
                    {"op":"click","ref":file,"say":"Open the File menu","demo":true},
                    {"op":"click","role":"button","name":"Export\u{2026}","say":"Choose Export"},
                    {"op":"set","role":"combobox","name":"Format","value":"PDF","say":"Pick PDF as the format"},
                    {"op":"click","role":"button","name":"Save","say":"Save it"}
                ]}),
            )?;
            println!("{}", s.trim_end());
            println!("Follow the ring in the test window. Esc pauses, Esc twice stops.");
            let g = gid(&s)?;
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(300) {
                if ev.wait(0, &g, "finished", None, 200).is_some()
                    || ev.wait(0, &g, "stopped", None, 0).is_some()
                    || !win32::is_window(t.hwnd)
                {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(800));
            Ok(())
        })();
        c.stop();
        r
    })();
    t.end();
    r
}

pub fn run(exe: &Path) -> Result<(), String> {
    println!();
    println!("[guide] launching the test window (guide layout)");
    let at = spot();
    println!("test window at ({}, {})", at.0, at.1);
    let t = TestWin::spawn_with(exe, TITLE, at, &["--guide", "--topmost"])?;
    let pipe_name = format!("skyclimb-guide-{}", std::process::id());
    let r = flows(exe, &t, &pipe_name);
    t.end();
    r
}

/// `skyclimb test-probe --pid P <state | reset | invoke NAME | toggle NAME | combo INDEX | center NAME>`: reads or
/// plays the user's part on a test window that a check started (the voice end-to-end run uses it). Only
/// windows of process P whose class is the test window's are touched; nothing is typed or clicked.
pub fn probe(args: &[String]) -> Result<(), String> {
    let pid: u32 = args
        .iter()
        .position(|a| a == "--pid")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .ok_or("test-probe --pid P <state|reset|invoke NAME|toggle NAME|combo INDEX|center NAME>")?;
    let rest: Vec<&str> = args.iter().map(String::as_str).skip_while(|a| *a != "--pid").skip(2).collect();
    let main = win32::top_level_windows()
        .into_iter()
        .find(|&w| win32::window_pid(w) == pid && win32::class_name(w) == crate::sys::testwin::MAIN_CLASS)
        .ok_or("no test window for that process")?;
    match rest.as_slice() {
        ["state"] => println!("{}", crate::sys::testwin::probe_state(pid)?),
        ["reset"] => {
            reset(pid, main);
            println!("{}", crate::sys::testwin::probe_state(pid)?);
        }
        ["center", name] => {
            let (x, y) = crate::sys::testwin::probe_center(pid, name)?;
            println!("{x} {y}");
        }
        [what @ ("invoke" | "toggle" | "combo" | "focus"), arg] => {
            let sim = Sim {
                worker: uia::Worker::spawn(2000, 2000)?,
                h: main,
                pid,
            };
            let at = match *what {
                "invoke" => sim.act(arg, BUTTON, Pattern::Invoke)?,
                "toggle" => sim.act(arg, CHECKBOX, Pattern::Toggle)?,
                // Keyboard focus into a text field of the test window (dictation runs type there).
                // A multi-line edit is a Document to UI Automation.
                "focus" => sim
                    .act(arg, 50004, Pattern::Focus)
                    .or_else(|_| sim.act(arg, 50030, Pattern::Focus))?,
                _ => sim.choose_combo("SkyclimbTestExport", arg.parse().map_err(|_| "combo INDEX")?)?,
            };
            println!("at {at}");
        }
        _ => return Err("test-probe --pid P <state|reset|invoke NAME|toggle NAME|combo INDEX|center NAME>".into()),
    }
    Ok(())
}

/// `test-probe reset`: closes the test window's menus and Export dialog (a posted WM_CLOSE to this
/// test window's process only; nothing is clicked or typed, focus stays), so the next scenario of a
/// run starts with nothing open. Each scenario checks a status the one before does not leave.
fn reset(pid: u32, main: isize) {
    let mut closed = false;
    for w in win32::top_level_windows() {
        if w == main || win32::window_pid(w) != pid || !win32::info(w).visible {
            continue;
        }
        let menu = win32::stored_title(w).ends_with(" menu");
        if menu || win32::class_name(w) == "SkyclimbTestExport" {
            closed |= win32::post_close(w);
        }
    }
    if closed {
        thread::sleep(Duration::from_millis(200));
    }
}

/// The simulated user: UIA pattern calls on the test window from this process.
struct Sim {
    worker: uia::Worker,
    h: isize,
    pid: u32,
}

impl Sim {
    /// One pattern call on the single control named `name` (of control type `ct`) in the test window or
    /// its menus and dialogs. Returns the wall-clock ms just before the call.
    /// Picks item `index` in the combo box of our test window's dialog of class `class`, as the drop-down
    /// list does when the user clicks an item: CB_SETCURSEL, then CBN_SELCHANGE to the dialog.
    fn choose_combo(&self, class: &str, index: usize) -> Result<u64, String> {
        let dlg = win32::top_level_windows()
            .into_iter()
            .find(|&w| win32::window_pid(w) == self.pid && win32::class_name(w) == class)
            .ok_or_else(|| format!("no {class} window"))?;
        let at = crate::paths::wall_ms();
        crate::sys::testwin::choose_combo(dlg, index)?;
        println!("  simulated user: combo item {index} (window messages)");
        Ok(at)
    }

    fn act(&self, name: &str, ct: i32, p: Pattern) -> Result<u64, String> {
        self.act_in(None, name, ct, p)
    }

    /// `act`, reading only the test window's top-level window of class `class` (a dialog) when given.
    fn act_in(&self, class: Option<&str>, name: &str, ct: i32, p: Pattern) -> Result<u64, String> {
        let root = match class {
            Some(c) => win32::top_level_windows()
                .into_iter()
                .find(|&w| win32::window_pid(w) == self.pid && win32::class_name(w) == c)
                .ok_or_else(|| format!("no {c} window"))?,
            None => self.h,
        };
        match self.act_once(root, class.is_none(), name, ct, p.clone()) {
            Err(e) if e.contains("Malformed") || e.contains("0x8") => {
                thread::sleep(Duration::from_millis(100));
                self.act_once(root, class.is_none(), name, ct, p)
            }
            r => r,
        }
    }

    fn act_once(&self, h: isize, with_surfaces: bool, name: &str, ct: i32, p: Pattern) -> Result<u64, String> {
        let (pid, name_s) = (self.pid, name.to_string());
        let r = self
            .worker
            .run(Duration::from_secs(10), move |u| -> Result<u64, String> {
                let extra: Vec<isize> = win32::top_level_windows()
                    .into_iter()
                    .filter(|_| with_surfaces)
                    .filter(|&w| w != h && win32::window_pid(w) == pid && win32::info(w).visible && win32::class_name(w) != "ComboLBox")
                    .collect();
                let lim = Limits {
                    node_budget: 4000,
                    deadline: Duration::from_secs(5),
                };
                let t_read = std::time::Instant::now();
                let acq = u.read_window(h, &extra, lim)?;
                let read_took = t_read.elapsed();
                let hits: Vec<&uia::Node> = acq
                    .nodes
                    .iter()
                    .filter(|n| n.name.trim_end_matches(':') == name_s && n.control_type == ct)
                    .collect();
                let [n] = hits.as_slice() else {
                    return Err(format!("{} controls named {name_s:?}", hits.len()));
                };
                let key = (n.runtime_id.clone(), n.control_type);
                // Reading the window wakes the guide (it reacts to window events). A real click comes
                // without a read before it, so let that read finish before acting. The guide's read
                // takes about as long as this one did, which on a busy machine is several hundred ms.
                thread::sleep(Duration::from_millis(200).max(read_took * 2));
                let at = crate::paths::wall_ms();
                // The simulated user is this check process: its own stop cell, never stopped.
                let expect = crate::stopcell::create().load(std::sync::atomic::Ordering::SeqCst);
                match u.dispatch_key(h, &key, p, expect) {
                    Dispatch::Sent { result: Ok(()), .. } => Ok(at),
                    Dispatch::Sent { result: Err((e, _)), .. } => Err(e),
                    Dispatch::NotSent(e) => Err(e),
                    o => Err(format!("{o:?}")),
                }
            })
            .map_err(|e| format!("UIA: {e:?}"))?;
        println!("  simulated user: {name} ({})", p_name(ct));
        r
    }
}

fn p_name(ct: i32) -> &'static str {
    match ct {
        BUTTON => "invoke",
        CHECKBOX => "toggle",
        LIST_ITEM => "select",
        COMBO => "expand or collapse",
        _ => "pattern",
    }
}

/// Guide events from the pipe, in arrival order.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<Value>>>);

impl Events {
    fn start(pipe_name: &str) -> Result<Events, String> {
        let rx = pipe::subscribe(pipe_name, "guide subscribe")?;
        let ev = Events::default();
        let v = ev.0.clone();
        thread::spawn(move || {
            while let Ok(l) = rx.recv() {
                let Ok(j) = serde_json::from_str::<Value>(&l) else { continue };
                if j.get("guide").is_some()
                    && let Ok(mut v) = v.lock()
                {
                    println!(
                        "  << {} {} step {} t {} ms: {}",
                        j["guide"].as_str().unwrap_or("?"),
                        j["event"].as_str().unwrap_or("?"),
                        j["step"],
                        j["t"],
                        j["text"].as_str().unwrap_or_default()
                    );
                    v.push(j);
                }
            }
        });
        Ok(ev)
    }

    fn len(&self) -> usize {
        self.0.lock().map(|v| v.len()).unwrap_or(0)
    }

    /// The first event at or after `from` of guide `g` with this kind (and step), waiting up to `ms`.
    fn wait(&self, from: usize, g: &str, kind: &str, step: Option<u64>, ms: u64) -> Option<(usize, Value)> {
        let t = Instant::now();
        loop {
            if let Ok(v) = self.0.lock() {
                for (i, e) in v.iter().enumerate().skip(from) {
                    if e["guide"] == g && e["event"] == kind && step.is_none_or(|s| e["step"] == s) {
                        return Some((i, e.clone()));
                    }
                }
            }
            if t.elapsed() > Duration::from_millis(ms) {
                return None;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// `wait` for an event whose text contains `needle`.
    fn wait_text(&self, from: usize, g: &str, kind: &str, needle: &str, ms: u64) -> Option<(usize, Value)> {
        let t = Instant::now();
        let mut from = from;
        loop {
            let left = (ms as u128).saturating_sub(t.elapsed().as_millis()) as u64;
            let (i, e) = self.wait(from, g, kind, None, left)?;
            if e["text"].as_str().unwrap_or_default().contains(needle) {
                return Some((i, e));
            }
            from = i + 1;
        }
    }

    fn of(&self, g: &str) -> Vec<Value> {
        self.0
            .lock()
            .map(|v| v.iter().filter(|e| e["guide"] == g).cloned().collect())
            .unwrap_or_default()
    }
}

fn gid(text: &str) -> Result<String, String> {
    text.split_whitespace()
        .nth(1)
        .filter(|w| w.starts_with('g'))
        .map(str::to_string)
        .ok_or_else(|| format!("no guide id in {:?}", text.lines().next().unwrap_or_default()))
}

fn ring_of(status: &str) -> Option<[i32; 4]> {
    let l = status.lines().find(|l| l.starts_with("ring at ["))?;
    let v: Vec<i32> = l["ring at [".len()..l.len() - 1]
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .collect();
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

fn pct(v: &[u64], p: f64) -> u64 {
    if v.is_empty() {
        return 0;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    s[((s.len() - 1) as f64 * p).round() as usize]
}

fn flows(exe: &Path, t: &TestWin, pipe_name: &str) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut times: Vec<(String, Duration)> = Vec::new();
    let one: &OsStr = OsStr::new("1");
    // The trace gives the time per phase (wait, narrow or full read, step and paint, event to marks).
    let mut c = Client::start_env(
        exe,
        &["--pointer", "instant", "--test-control", "--control-pipe", pipe_name],
        &[("SKYCLIMB_GUIDE_CONFINE", one), ("SKYCLIMB_GUIDE_TRACE", one)],
    )?;
    let sim = Sim {
        worker: uia::Worker::spawn(2000, 2000)?,
        h: t.hwnd,
        pid: t.child.id(),
    };
    let mut lat: Vec<u64> = Vec::new();
    let r = checks(&mut c, t, &sim, pipe_name, &mut problems, &mut times, &mut lat);
    c.stop();
    r?;
    println!();
    println!("== guide: wall time per call ==");
    for (n, d) in &times {
        println!("  {n:<44} {:>8.1} ms", d.as_secs_f64() * 1000.0);
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{} problem(s): {}", problems.len(), problems.join("; ")))
    }
}

fn text(e: &Value) -> &str {
    e["text"].as_str().unwrap_or_default()
}

/// Closes the Export dialog if a case left it open, so the next case starts clean.
fn close_export(sim: &Sim) {
    if win32::top_level_windows()
        .into_iter()
        .any(|w| win32::window_pid(w) == sim.pid && win32::class_name(w) == "SkyclimbTestExport")
    {
        let _ = sim.act("Cancel", BUTTON, Pattern::Invoke);
        thread::sleep(Duration::from_millis(250));
    }
}

/// Plans the way models wrote them in real runs, followed by the simulated user: a guessed menu item
/// name, an item of a closed list, a command whose menu is closed (merged steps), going back with the
/// menu still open and then picking the item, a control that never appears (a failed event), and a
/// window that keeps changing while the step stays undone (the watchdog).
fn plans_as_models_write_them(
    c: &mut Client,
    sim: &Sim,
    ev: &Events,
    w: &str,
    file: &str,
    problems: &mut Vec<String>,
    times: &mut Vec<(String, Duration)>,
) -> Result<(), String> {
    println!("\n== plans as models write them ==");
    let stop = |c: &mut Client, times: &mut Vec<(String, Duration)>, g: &str| {
        let _ = call(c, times, &format!("stop {g}"), "batch", json!({"guide":g,"do":"stop"}));
    };

    // A guessed menu item: File is done when the File menu opens (not a wrong turn), and the guess is
    // matched to Export… and named to the agent.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (guessed name)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[
            {"op":"click","ref":file,"say":"Open the File menu"},
            {"op":"click","name":"Export as PDF","say":"Choose Export as PDF"}
        ]}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    thread::sleep(Duration::from_millis(200));
    let k = ev.len();
    sim.act("File", BUTTON, Pattern::Invoke)?;
    let s2 = ev.wait(k, &g, "step", Some(2), 3000);
    want(
        problems,
        "guessed name: File done when its menu opens, step 2 shown",
        ev.wait(k, &g, "done", Some(1), 100).is_some() && s2.is_some(),
    );
    let rn = ev.wait(k, &g, "renamed", Some(2), 1500);
    println!("  event: {}", rn.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "guessed name: matched to Export\u{2026} and named",
        rn.is_some_and(|(_, e)| text(&e).contains("Export\u{2026}")),
    );
    want(
        problems,
        "guessed name: the File menu is not a wrong turn",
        ev.wait(k, &g, "wrong", None, 10).is_none(),
    );
    let k = ev.len();
    sim.act("Export\u{2026}", BUTTON, Pattern::Invoke)?;
    want(
        problems,
        "guessed name: the guide finishes",
        ev.wait(k, &g, "finished", None, 3000).is_some(),
    );
    stop(c, times, &g);
    close_export(sim);

    // An item of a closed list ("select PDF"): the Format list is marked first, and the step is done
    // when the list shows PDF.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (item of a closed list)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[
            {"op":"click","ref":file},
            {"op":"click","name":"Export\u{2026}"},
            {"op":"select","name":"PDF","say":"Pick PDF"},
            {"op":"click","name":"Save"}
        ]}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    thread::sleep(Duration::from_millis(200));
    sim.act("File", BUTTON, Pattern::Invoke)?;
    ev.wait(k, &g, "step", Some(2), 3000);
    thread::sleep(Duration::from_millis(150));
    let k = ev.len();
    sim.act("Export\u{2026}", BUTTON, Pattern::Invoke)?;
    let via = ev.wait(k, &g, "via", Some(3), 3000);
    println!("  event: {}", via.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "closed list: PDF is an item of Format, the list is marked first",
        via.is_some_and(|(_, e)| text(&e).contains("Format")) && ev.wait(k, &g, "step", Some(3), 100).is_some(),
    );
    thread::sleep(Duration::from_millis(150));
    let k = ev.len();
    sim.choose_combo("SkyclimbTestExport", 1)?;
    want(
        problems,
        "closed list: PDF chosen, step 4 shown",
        ev.wait(k, &g, "step", Some(4), 3000).is_some(),
    );
    thread::sleep(Duration::from_millis(150));
    let k = ev.len();
    sim.act("Save", BUTTON, Pattern::Invoke)?;
    want(
        problems,
        "closed list: the guide finishes",
        ev.wait(k, &g, "finished", None, 3000).is_some(),
    );
    stop(c, times, &g);
    close_export(sim);

    // Merged steps: one step for a command in a closed menu. File is marked first; opening it is not
    // a wrong turn; picking Export… finishes.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (command in a closed menu)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","name":"Export\u{2026}","say":"Choose Export"}]}),
    )?;
    want(
        problems,
        "closed menu: the plan says where the command usually is",
        s.contains("usually in the File menu"),
    );
    let g = gid(&s)?;
    let via = ev.wait(k, &g, "via", Some(1), 3000);
    println!("  event: {}", via.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "closed menu: File is marked to open first",
        via.is_some_and(|(_, e)| text(&e).contains("File menu")),
    );
    thread::sleep(Duration::from_millis(200));
    let k = ev.len();
    sim.act("File", BUTTON, Pattern::Invoke)?;
    thread::sleep(Duration::from_millis(600));
    want(
        problems,
        "closed menu: opening File is not a wrong turn",
        ev.wait(k, &g, "wrong", None, 10).is_none(),
    );
    let k = ev.len();
    sim.act("Export\u{2026}", BUTTON, Pattern::Invoke)?;
    want(
        problems,
        "closed menu: the guide finishes",
        ev.wait(k, &g, "finished", None, 3000).is_some(),
    );
    stop(c, times, &g);
    close_export(sim);

    // The real run's plan (File, Export…, select PDF) with "go back" while the File menu stays open:
    // the user picks Export… from it, the guide jumps ahead, and PDF then finishes it.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (back, then the item)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[
            {"op":"click","ref":file,"say":"Click File"},
            {"op":"click","name":"Export\u{2026}","say":"Choose Export"},
            {"op":"select","name":"PDF","say":"Pick PDF"}
        ]}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    thread::sleep(Duration::from_millis(200));
    sim.act("File", BUTTON, Pattern::Invoke)?;
    ev.wait(k, &g, "step", Some(2), 3000);
    let k = ev.len();
    let _ = call(c, times, "back", "batch", json!({"guide":g,"do":"back"}))?;
    ev.wait(k, &g, "back", Some(1), 2000);
    thread::sleep(Duration::from_millis(300));
    let k = ev.len();
    sim.act("Export\u{2026}", BUTTON, Pattern::Invoke)?;
    let j = ev.wait(k, &g, "jumped", Some(2), 3000);
    want(
        problems,
        "back with the menu open, then Export\u{2026}: the guide jumps to step 3",
        j.is_some() && ev.wait(k, &g, "step", Some(3), 3000).is_some(),
    );
    thread::sleep(Duration::from_millis(150));
    let k = ev.len();
    sim.choose_combo("SkyclimbTestExport", 1)?;
    want(
        problems,
        "back, then the item: PDF finishes the guide",
        ev.wait(k, &g, "finished", None, 3000).is_some(),
    );
    stop(c, times, &g);
    close_export(sim);

    // A control that never appears: a failed event that says what is on screen, then the guide ends.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (never appears)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","role":"button","name":"Publish"}]}),
    )?;
    let g = gid(&s)?;
    let f = ev.wait(k, &g, "failed", Some(1), 16_000);
    println!("  event: {}", f.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "missing for good: a failed event with what is on screen",
        f.is_some_and(|(_, e)| text(&e).contains("on screen now")),
    );
    let (st, _) = call(c, times, "status (failed)", "batch", json!({"guide":g,"do":"status"}))?;
    want(problems, "missing for good: status says failed", st.contains(" failed ("));
    want(
        problems,
        "missing for good: no stopped event after failed",
        ev.wait(k, &g, "stopped", None, 300).is_none(),
    );

    // The watchdog: the window keeps changing (the View menu opens and closes) while the step stays
    // undone; the agent is told once what is on screen.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (watchdog)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","role":"button","name":"Invite"}]}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    for _ in 0..4 {
        thread::sleep(Duration::from_millis(250));
        sim.act("View", BUTTON, Pattern::Invoke)?;
    }
    let st = ev.wait(k, &g, "stuck", Some(1), 3000);
    println!("  event: {}", st.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "watchdog: no progress after changes is reported with what is on screen",
        st.is_some_and(|(_, e)| text(&e).contains("on screen now")),
    );
    stop(c, times, &g);
    // The View menu is closed again after an even number of clicks.
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn checks(
    c: &mut Client,
    t: &TestWin,
    sim: &Sim,
    pipe_name: &str,
    problems: &mut Vec<String>,
    times: &mut Vec<(String, Duration)>,
    lat: &mut Vec<u64>,
) -> Result<(), String> {
    init(c, true)?;
    let ev = Events::start(pipe_name)?;
    let (tw, _) = call(c, times, "windows", "windows", json!({"filter":TITLE}))?;
    let w = tw
        .lines()
        .find(|l| l.contains(&format!("\"{TITLE}\"")))
        .and_then(|l| l.split(' ').next())
        .ok_or("test window not listed")?
        .to_string();
    let (o, _) = call(c, times, "snapshot", "snapshot", json!({"window":w}))?;
    let file = find_ref(&o, "button", Some("File"))?;
    let export_steps = json!([
        {"op":"click","ref":file,"say":"Open the File menu"},
        {"op":"click","role":"button","name":"Export\u{2026}","say":"Choose Export"},
        {"op":"set","role":"combobox","name":"Format","value":"PDF","say":"Pick PDF"},
        {"op":"click","role":"button","name":"Save","say":"Save it"}
    ]);
    let stop = |c: &mut Client, times: &mut Vec<(String, Duration)>, g: &str| {
        let _ = call(c, times, &format!("stop {g}"), "batch", json!({"guide":g,"do":"stop"}));
    };

    // Preview: step 1 ringed, the later ones labelled on the control that reveals them.
    println!("\n== preview ==");
    let from = ev.len();
    let (p, e) = call(
        c,
        times,
        "batch preview",
        "batch",
        json!({"window":w,"mode":"preview","steps":export_steps}),
    )?;
    want(problems, "preview returns at once with the plan", !e && p.starts_with("PREVIEW"));
    want(
        problems,
        "preview: step 1 on screen",
        p.lines().nth(1).is_some_and(|l| l.contains("on screen")),
    );
    want(
        problems,
        "preview: step 2 not on screen yet",
        p.lines().nth(2).is_some_and(|l| l.contains("not on screen yet")),
    );
    let g = gid(&p)?;
    let pe = ev.wait(from, &g, "preview", None, 3000);
    println!("  event: {}", pe.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "preview event: step 2 appears after step 1",
        pe.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("2: appears after step 1")),
    );
    let (st, _) = call(c, times, "status preview", "batch", json!({"guide":g,"do":"status"}))?;
    want(
        problems,
        "nothing acted on in preview",
        st.lines().skip(1).all(|l| !l.contains(" done ")),
    );
    stop(c, times, &g);

    // The four step guide, done by the simulated user, with a wrong turn on the way.
    println!("\n== guide: File, Export, format, Save ==");
    let from = ev.len();
    let (s, e) = call(
        c,
        times,
        "batch guide (4 steps)",
        "batch",
        json!({"window":w,"mode":"guide","steps":export_steps}),
    )?;
    want(problems, "guide returns at once with an id", !e && s.starts_with("GUIDE"));
    let g = gid(&s)?;
    let s1 = ev.wait(from, &g, "step", Some(1), 3000);
    want(
        problems,
        "step 1 shown with its say",
        s1.as_ref().is_some_and(|(_, e)| e["say"] == "Open the File menu"),
    );
    thread::sleep(Duration::from_millis(300));
    let (st, _) = call(c, times, "status (step 1)", "batch", json!({"guide":g,"do":"status"}))?;
    let ring1 = ring_of(&st);
    want(problems, "step 1 has a ring on File", ring1.is_some());

    // Marks follow the window.
    let fr = win32::window_rect(t.hwnd).ok_or("no window rect")?;
    win32::move_window_no_activate(t.hwnd, fr[0] + 40, fr[1] + 30);
    thread::sleep(Duration::from_millis(400));
    let (st, _) = call(c, times, "status (window moved)", "batch", json!({"guide":g,"do":"status"}))?;
    let ring2 = ring_of(&st);
    println!("  ring before {ring1:?}, after moving the window by (40, 30): {ring2:?}");
    want(
        problems,
        "the ring follows the window",
        matches!((ring1, ring2), (Some(a), Some(b)) if b[0] - a[0] == 40 && b[1] - a[1] == 30),
    );
    win32::move_window_no_activate(t.hwnd, fr[0], fr[1]);
    thread::sleep(Duration::from_millis(300));

    let k = ev.len();
    let at = sim.act("File", BUTTON, Pattern::Invoke)?;
    let s2 = ev.wait(k, &g, "step", Some(2), 3000);
    if let Some((_, e)) = &s2 {
        lat.push(e["wall"].as_u64().unwrap_or(at).saturating_sub(at));
    }
    want(
        problems,
        "File: step 1 done, step 2 shown",
        ev.wait(k, &g, "done", Some(1), 100).is_some() && s2.is_some(),
    );

    // Wrong: the View menu instead of Export (it closes the File menu).
    let k = ev.len();
    sim.act("View", BUTTON, Pattern::Invoke)?;
    let wr = ev.wait_text(k, &g, "wrong", "opened", 3000);
    println!("  event: {}", wr.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "wrong action named (View menu) with the way back",
        wr.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("\"View menu\"")),
    );
    let bk = ev.wait(k, &g, "back", Some(1), 2000);
    want(problems, "File menu closed: back to step 1", bk.is_some());
    let k = ev.len();
    sim.act("View", BUTTON, Pattern::Invoke)?;
    let rc = ev.wait(k, &g, "recovered", None, 3000);
    println!("  event: {}", rc.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(problems, "recovered when the View menu closed", rc.is_some());
    thread::sleep(Duration::from_millis(200));
    let k = ev.len();
    let at = sim.act("File", BUTTON, Pattern::Invoke)?;
    if let Some((_, e)) = ev.wait(k, &g, "step", Some(2), 3000) {
        lat.push(e["wall"].as_u64().unwrap_or(at).saturating_sub(at));
    }
    thread::sleep(Duration::from_millis(150));
    let k = ev.len();
    let at = sim.act("Export\u{2026}", BUTTON, Pattern::Invoke)?;
    let s3 = ev.wait(k, &g, "step", Some(3), 3000);
    if let Some((_, e)) = &s3 {
        lat.push(e["wall"].as_u64().unwrap_or(at).saturating_sub(at));
    }
    want(problems, "Export: step 2 done, step 3 shown", s3.is_some());
    let _ = call(c, times, "snapshot (Export dialog)", "snapshot", json!({"window":w}));
    thread::sleep(Duration::from_millis(150));
    // A dropped-down Win32 combo box breaks UIA cached reads, so the choice is simulated with the
    // messages the list sends when an item is picked.
    let k = ev.len();
    let at = sim.choose_combo("SkyclimbTestExport", 1)?;
    let s4 = ev.wait(k, &g, "step", Some(4), 3000);
    if let Some((_, e)) = &s4 {
        lat.push(e["wall"].as_u64().unwrap_or(at).saturating_sub(at));
    }
    want(problems, "PDF chosen: step 3 done (selection read), step 4 shown", s4.is_some());
    thread::sleep(Duration::from_millis(150));
    let k = ev.len();
    let at = sim.act("Save", BUTTON, Pattern::Invoke)?;
    let fin = ev.wait(k, &g, "finished", None, 3000);
    if let Some((_, e)) = ev.wait(k, &g, "done", Some(4), 10) {
        lat.push(e["wall"].as_u64().unwrap_or(at).saturating_sub(at));
    }
    want(problems, "Save: step 4 done (dialog closed), guide finished", fin.is_some());
    let (o, _) = call(c, times, "snapshot after Save", "snapshot", json!({"window":w}))?;
    want(problems, "the test window says Exported PDF", o.contains("Exported PDF"));
    want(
        problems,
        "events come as notes on the next result",
        o.contains(&format!("guide {g} finished")),
    );

    // Event order: marks then events, seq and t increasing, step before its done.
    let all = ev.of(&g);
    let seq_ok = all
        .windows(2)
        .all(|p| p[1]["seq"].as_u64() > p[0]["seq"].as_u64() && p[1]["t"].as_u64() >= p[0]["t"].as_u64());
    want(problems, "events in order with monotonic seq and t", seq_ok && !all.is_empty());
    let order: Vec<String> = all
        .iter()
        .map(|e| {
            format!(
                "{}{}",
                e["event"].as_str().unwrap_or("?"),
                e["step"].as_u64().map(|s| format!(":{s}")).unwrap_or_default()
            )
        })
        .collect();
    println!("  events: {}", order.join(" "));
    for s in 1..=4 {
        let shown = order.iter().position(|o| *o == format!("step:{s}"));
        let done = order.iter().rposition(|o| *o == format!("done:{s}"));
        want(
            problems,
            &format!("step {s} shown before done"),
            matches!((shown, done), (Some(a), Some(b)) if a < b),
        );
    }

    plans_as_models_write_them(c, sim, &ev, &w, &file, problems, times)?;

    // Already done: a guide whose first step holds is skipped.
    println!("\n== skip, disabled, missing, ambiguous, off-screen ==");
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (Apply while unticked)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","role":"button","name":"Apply"}]}),
    )?;
    want(
        problems,
        "plan says Apply is disabled and why",
        s.contains("disabled: tick \"Enable apply\" first"),
    );
    let g = gid(&s)?;
    let d = ev.wait(k, &g, "disabled", Some(1), 3000);
    println!("  event: {}", d.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "disabled target: event with the reason",
        d.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("tick \"Enable apply\" first")),
    );
    stop(c, times, &g);
    sim.act("Enable apply", CHECKBOX, Pattern::Toggle)?;
    thread::sleep(Duration::from_millis(200));
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (already ticked)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"check","role":"checkbox","name":"Enable apply"},{"op":"click","role":"button","name":"Apply"}]}),
    )?;
    let g = gid(&s)?;
    let sk = ev.wait(k, &g, "skipped", Some(1), 3000);
    println!("  event: {}", sk.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "already-done step skipped and said",
        sk.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("already done")),
    );
    want(
        problems,
        "then the next step is shown",
        ev.wait(k, &g, "step", Some(2), 2000).is_some(),
    );
    stop(c, times, &g);

    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (missing)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","role":"button","name":"Publish"}]}),
    )?;
    let g = gid(&s)?;
    let m = ev.wait(k, &g, "missing", Some(1), 4000);
    println!("  event: {}", m.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "missing target: event says what is missing",
        m.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("Publish")),
    );
    let (st, _) = call(c, times, "status (missing)", "batch", json!({"guide":g,"do":"status"}))?;
    want(problems, "missing target: no ring", ring_of(&st).is_none());
    stop(c, times, &g);

    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (ambiguous)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","role":"button","name":"Dup"}]}),
    )?;
    let g = gid(&s)?;
    let a = ev.wait(k, &g, "ambiguous", Some(1), 3000);
    println!("  event: {}", a.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "ambiguous target: asks which",
        a.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("which one")),
    );
    stop(c, times, &g);

    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (off-screen)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"select","name":"Item 28"}]}),
    )?;
    let g = gid(&s)?;
    let os = ev.wait(k, &g, "offscreen", Some(1), 3000);
    println!("  event: {}", os.as_ref().map(|e| e.1.to_string()).unwrap_or_default());
    want(
        problems,
        "off-screen target: wedge and a scroll hint",
        os.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("scroll down")),
    );
    stop(c, times, &g);
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (off-screen, scroll:true)",
        "batch",
        json!({"window":w,"mode":"guide","scroll":true,"steps":[{"op":"select","name":"Item 28"}]}),
    )?;
    let g = gid(&s)?;
    thread::sleep(Duration::from_millis(800));
    let (st, _) = call(c, times, "status (scrolled)", "batch", json!({"guide":g,"do":"status"}))?;
    want(
        problems,
        "scroll:true brings the target into view and rings it",
        ring_of(&st).is_some() && ev.wait(k, &g, "offscreen", Some(1), 10).is_some(),
    );
    stop(c, times, &g);

    // do-step, back, do-rest.
    println!("\n== do-step, back, do-rest, pause, stop ==");
    sim.act("Enable apply", CHECKBOX, Pattern::Toggle)?; // untick again
    thread::sleep(Duration::from_millis(200));
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (tick, apply)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"check","role":"checkbox","name":"Enable apply"},{"op":"click","role":"button","name":"Apply"}]}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    let (r, e) = call(c, times, "do-step", "batch", json!({"guide":g,"do":"do-step"}))?;
    want(problems, "do-step runs the step through the act path", !e && r.contains("do-step"));
    let ds = ev.wait(k, &g, "done", Some(1), 3000);
    want(
        problems,
        "do-step: step 1 done by the agent",
        ds.is_some_and(|(_, e)| e["text"].as_str().unwrap_or_default().contains("agent")),
    );
    want(problems, "do-step: step 2 shown", ev.wait(k, &g, "step", Some(2), 3000).is_some());
    let k = ev.len();
    let (r, _) = call(c, times, "back", "batch", json!({"guide":g,"do":"back"}))?;
    want(problems, "back accepted", r.contains("back"));
    want(problems, "back: event", ev.wait(k, &g, "back", Some(1), 2000).is_some());
    want(
        problems,
        "back onto a step that holds: skipped as already done",
        ev.wait(k, &g, "skipped", Some(1), 2000).is_some(),
    );
    let k = ev.len();
    let approvals = super::Approvals::start(pipe_name)?;
    let (r, e) = call(c, times, "do-rest", "batch", json!({"guide":g,"do":"do-rest"}))?;
    let r = if let Some(id) = r
        .split("NEEDS_APPROVAL id=")
        .nth(1)
        .map(|x| x.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>())
    {
        approvals.approve(pipe_name, &id)?;
        call(
            c,
            times,
            "do-rest (approved)",
            "batch",
            json!({"guide":g,"do":"do-rest","approval":id}),
        )?
        .0
    } else {
        let _ = e;
        r
    };
    want(problems, "do-rest runs the remaining steps", r.contains("do-rest"));
    want(
        problems,
        "do-rest: guide finished",
        ev.wait(k, &g, "finished", None, 3000).is_some(),
    );
    let (o, _) = call(c, times, "snapshot after do-rest", "snapshot", json!({"window":w}))?;
    want(problems, "the test window says Applied", o.contains("Applied"));

    // Pause and stop over the pipe; the marks follow nothing while paused.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (pause/stop)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","ref":file}]}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    let r = pipe::send(pipe_name, "guide pause")?;
    println!("pipe guide pause: {r}");
    want(problems, "pause: event", ev.wait(k, &g, "paused", Some(1), 2000).is_some());
    thread::sleep(Duration::from_millis(300));
    let (st, _) = call(c, times, "status (paused)", "batch", json!({"guide":g,"do":"status"}))?;
    want(
        problems,
        "paused: status says so, marks hidden",
        st.contains(" paused") && ring_of(&st).is_none(),
    );
    let k2 = ev.len();
    let r = pipe::send(pipe_name, "guide resume")?;
    println!("pipe guide resume: {r}");
    want(
        problems,
        "resume: step shown again",
        ev.wait(k2, &g, "step", Some(1), 2000).is_some(),
    );
    let r = pipe::send(pipe_name, "guide stop")?;
    println!("pipe guide stop: {r}");
    want(problems, "stop: event", ev.wait(k2, &g, "stopped", Some(1), 2000).is_some());
    let (st, _) = call(c, times, "status (stopped)", "batch", json!({"guide":g,"do":"status"}))?;
    want(problems, "stopped: status says so", st.contains("stopped"));

    // Explain and light.
    println!("\n== explain, light ==");
    let (o, _) = call(c, times, "snapshot (explain)", "snapshot", json!({"window":w}))?;
    let apply = find_ref(&o, "button", Some("Apply"))?;
    let enable = find_ref(&o, "checkbox", Some("Enable apply"))?;
    let (r, e) = call(
        c,
        times,
        "draw explain",
        "draw",
        json!({"window":w,"marks":[{"kind":"explain","on":apply,"text":"Applies your changes","links":[[enable,"turns it on"],[file,"more options"]]}]}),
    )?;
    want(problems, "explain mark drawn", !e && !r.contains("error"));
    let r = pipe::send(pipe_name, "guide spoke-end")?;
    println!("pipe guide spoke-end: {r}");
    thread::sleep(Duration::from_millis(4600));
    let (l, _) = call(c, times, "draw list (after speech + 4 s)", "draw", json!({"window":w}))?;
    want(problems, "explain fades 4 s after speech ends", !l.contains("explain"));
    let (_, _) = call(
        c,
        times,
        "draw numbered",
        "draw",
        json!({"window":w,"marks":[{"kind":"step","on":file,"n":1,"tone":"plain"},{"kind":"step","on":apply,"n":2,"tone":"plain"}]}),
    )?;
    let (r, e) = call(c, times, "draw light 2", "draw", json!({"window":w,"light":2}))?;
    want(problems, "light switches the accent to badge 2", !e && r.contains("lit 2"));
    let r = pipe::send(pipe_name, "light 1")?;
    println!("pipe light 1: {r}");
    want(problems, "light over the pipe", r.contains("lit 1"));
    let _ = call(c, times, "draw clear", "draw", json!({"window":w,"clear":"all"}));

    // More runs of the same guide, done straight through, for the latency figures.
    println!("\n== latency runs ==");
    for run in 1..=3 {
        let k = ev.len();
        let (s, _) = call(
            c,
            times,
            &format!("batch guide (latency run {run})"),
            "batch",
            json!({"window":w,"mode":"guide","steps":export_steps}),
        )?;
        let g = gid(&s)?;
        ev.wait(k, &g, "step", Some(1), 3000);
        thread::sleep(Duration::from_millis(300));
        let mut ok = true;
        for (i, act) in ["File", "Export\u{2026}", "PDF", "Save"].iter().enumerate() {
            let k = ev.len();
            let at = if *act == "PDF" {
                sim.choose_combo("SkyclimbTestExport", 1)?
            } else {
                sim.act(act, BUTTON, Pattern::Invoke)?
            };
            let (kind, step) = if i == 3 { ("done", Some(4)) } else { ("step", Some(i as u64 + 2)) };
            match ev.wait(k, &g, kind, step, 3000) {
                Some((_, e)) => lat.push(e["wall"].as_u64().unwrap_or(at).saturating_sub(at)),
                None => ok = false,
            }
            thread::sleep(Duration::from_millis(250));
        }
        want(
            problems,
            &format!("latency run {run} finished"),
            ok && ev.wait(k, &g, "finished", None, 2000).is_some(),
        );
    }

    // Ghost demo: the agent pointer shows the step without acting.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (demo step)",
        "batch",
        json!({"window":w,"mode":"guide","steps":[{"op":"click","ref":file,"demo":true,"say":"This opens the menu"}]}),
    )?;
    let g = gid(&s)?;
    let d = ev.wait(k, &g, "demo", Some(1), 4000);
    want(problems, "demo step: shown with the pointer, nothing acted", d.is_some());
    thread::sleep(Duration::from_millis(200));
    let (st, _) = call(c, times, "status (demo)", "batch", json!({"guide":g,"do":"status"}))?;
    want(problems, "demo step still waits for the user", st.contains("1 active"));
    stop(c, times, &g);

    // Memory during a guide.
    let k = ev.len();
    let (s, _) = call(
        c,
        times,
        "batch guide (memory)",
        "batch",
        json!({"window":w,"mode":"guide","steps":export_steps}),
    )?;
    let g = gid(&s)?;
    ev.wait(k, &g, "step", Some(1), 3000);
    thread::sleep(Duration::from_millis(1500));
    if let Some(m) = win32::process_memory(c.child.id()) {
        println!(
            "memory during a guide: server working set {:.1} MB, private {:.1} MB",
            m.working_set as f64 / 1048576.0,
            m.private_bytes as f64 / 1048576.0
        );
    }
    for (pid, name) in win32::child_processes(c.child.id()) {
        if let Some(m) = win32::process_memory(pid).filter(|_| name.eq_ignore_ascii_case("skyclimb.exe")) {
            println!(
                "memory during a guide: worker working set {:.1} MB, private {:.1} MB",
                m.working_set as f64 / 1048576.0,
                m.private_bytes as f64 / 1048576.0
            );
        }
    }
    stop(c, times, &g);

    println!();
    println!(
        "simulated user action to the next step's marks on screen: n={} p50 {} ms p95 {} ms max {} ms (ms, in order: {lat:?})",
        lat.len(),
        pct(lat, 0.5),
        pct(lat, 0.95),
        lat.iter().max().copied().unwrap_or(0)
    );
    want(
        problems,
        "action to next mark p95 under 150 ms",
        !lat.is_empty() && pct(lat, 0.95) < 150,
    );
    Ok(())
}
