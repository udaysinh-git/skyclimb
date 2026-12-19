//! skyclimb: Windows desktop outlines and actions through UI Automation, served over MCP.
#![deny(unsafe_code)]

mod act;
mod approve;
mod apps;
mod batch;
mod bench;
mod caption;
mod check;
mod cursor;
mod diff;
mod extras;
mod gating;
mod guide;
mod hub;
mod keyplan;
mod keys;
mod launcher;
mod link;
mod log;
mod marks;
mod mutate;
mod notes;
mod outline;
mod paths;
mod png;
mod pointer;
mod prompt;
mod queue;
mod ready;
mod reflex_glue;
mod richtext;
mod runner;
mod safety;
mod screen;
mod serve;
mod session;
mod skills;
mod spots;
mod steps;
mod stopcell;
#[allow(unsafe_code)]
mod sys;
mod tools;
mod voiceops;
mod wbench;
mod wire;

use std::process::ExitCode;
use std::time::{Duration, Instant};

use sys::uia::{Limits, Strategy, Worker};
use sys::win32;

const USAGE: &str = "\
skyclimb

usage:
  skyclimb [up] [pop-up options]  check Claude Code (installed, logged in) and the speech model
                                  (fetched when missing), then start the voice pop-up, which starts
                                  Claude Code and the engine; all of it ends with this console.
                                  --bypass (or --approvals ask|strict|bypass) sets how often it
                                  asks before risky steps; the choice is kept in settings
  skyclimb doctor                 health report and the MCP registration for Claude Code, opencode
                                  and Codex
  skyclimb serve [--log] [--pointer off|instant|fast|balanced|deliberate] [--pointer-visible-in-capture]
                 [--approvals ask|bypass|strict] [--mode act|guide] [--preview on|off]
                 [--stop-key CHORD] [--quiet-ms N] [--control-pipe NAME] [--test-control]
                 [--in-process] [--standby on|off] [--paste-typing on] [--notes on]
                 [--queue-file on] [--audit-names on] [--images off] [--unpaired-control on] [--drag on]
                                  MCP server over stdio (--log: timings only, to runs/)
                                  UI Automation runs in a worker process that is killed and replaced
                                  when a call hangs (--standby on keeps a warm spare, default off);
                                  --in-process runs it on a thread instead
                 [--sessions on]  let `skyclimb attach` sessions join this engine (off by default)
  skyclimb attach --control-pipe NAME
                                  joins the engine serving NAME as one more MCP session over stdio
                                  (the pop-up's extra sessions; needs its pairing secret)
                                  --pointer defaults to SKYCLIMB_POINTER, then fast; --approvals to
                                  SKYCLIMB_APPROVALS, then ask; --mode to SKYCLIMB_MODE, then act;
                                  --stop-key to SKYCLIMB_STOP_KEY, then ctrl+alt+backspace
                                  (off: no stop chord, for when the voice pop-up owns it)
                                  --paste-typing on: text over 200 characters goes through the
                                  clipboard (other programs can read it meanwhile); --notes on:
                                  snapshots end with the app's saved notes; --queue-file on: spoken
                                  tasks are kept in queue.json; --audit-names on: the approval log
                                  records element names; --images off: no snapshot image (on by
                                  default; never of a window with a password field); --unpaired-control on: an
                                  engine with no pairing secret takes every pipe message (otherwise
                                  only stop and status); --drag on: the drag step works (both ends
                                  are checked like clicks). The other six are off by default.
                                  --test-control exists only in builds with the test-control feature
  skyclimb mcp-check [--only calc,charmap,testwin,features,hang,extras,guide,safety,bind,gesture,screen,reflex,dino] [--baseline <old skyclimb.exe>] [--notepad]
                    [--pointer off,instant,fast] [--gap-ms N] [--in-process]
                                  drive `serve` over MCP: Calculator (batch vs acts, once per pointer
                                  mode, default off), Character Map, the test window; --baseline times
                                  the same acts with another build; --notepad adds a Notepad scratch tab
  skyclimb test-window [--title T] [--at X,Y] [--hang-ms N] [--topmost] [--guide] [--plain] [--r4]
                                  a small Win32 window with a modal dialog, a list, a drawn chart and
                                  read-only text, used by mcp-check;
                                  --hang-ms adds Hang (its click handler blocks N ms) and Stall (the
                                  next WM_GETOBJECT blocks N ms); --guide adds File and View menus,
                                  an Export dialog, a disabled Apply and a Panel list (guide checks)
  skyclimb worker-bench [--n 200] [--charmap]
                                  UIA worker process vs in-process: snapshot and act p50/p95 on the
                                  test window (and Character Map), the wire alone, memory, recovery
  skyclimb dpi-check [--unaware]  compare UIA and window rects of a Calculator it launches
  skyclimb notes list | show <app> | clear <app> | clear --all
                                  the notes the agent keeps per app, in %LOCALAPPDATA%\\skyclimb\\notes
  skyclimb models [status | fetch | import <file>]   the screen store's optional icon detector
  skyclimb windows [--titles]
  skyclimb snapshot --hwnd <h> [--strategy subtree|children|walker] [--budget N] [--deadline-ms N]
  skyclimb snapshot --launch <target> [--strategy ...]   launch a bench target, print its outline, close it
  skyclimb bench [--n 30] [--strategies subtree,children] [--only key,key] [--budget N] [--deadline-ms N]
  skyclimb mutate-demo

bench targets: notepad calculator explorer settings terminal browser-blank browser-heavy vscode office
bench and snapshot --launch take --profile scratch|own (default scratch, or SKYCLIMB_BENCH_PROFILE):
own starts the browser and VS Code with your real profile, skipped if they are already running
";

struct Args(Vec<String>);

impl Args {
    fn flag(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .position(|a| a == name)
            .and_then(|i| self.0.get(i + 1))
            .map(|s| s.as_str())
    }
    fn num(&self, name: &str, default: u64) -> Result<u64, String> {
        match self.value(name) {
            None => Ok(default),
            Some(v) => v.parse().map_err(|_| format!("{name}: not a number: {v}")),
        }
    }
}

/// `--pointer`, else the SKYCLIMB_POINTER environment variable, else `fast`.
fn pointer_settings(a: &Args) -> Result<pointer::Settings, String> {
    let env = std::env::var("SKYCLIMB_POINTER").ok().filter(|s| !s.trim().is_empty());
    let mode = match a.value("--pointer").map(str::to_string).or(env) {
        Some(s) => pointer::Mode::parse(&s)?,
        None => pointer::Mode::default(),
    };
    Ok(pointer::Settings {
        mode,
        visible_in_capture: a.flag("--pointer-visible-in-capture"),
    })
}

/// A flag, else an environment variable, else nothing.
fn flag_or_env(a: &Args, flag: &str, env: &str) -> Option<String> {
    a.value(flag)
        .map(str::to_string)
        .or_else(|| std::env::var(env).ok().filter(|s| !s.trim().is_empty()))
}

fn serve_opts(a: &Args) -> Result<serve::ServeOpts, String> {
    let approvals = match flag_or_env(a, "--approvals", "SKYCLIMB_APPROVALS") {
        Some(s) => approve::Mode::parse(&s)?,
        None => approve::Mode::Ask,
    };
    let guide = match flag_or_env(a, "--mode", "SKYCLIMB_MODE").as_deref().map(str::trim) {
        None | Some("act") => false,
        Some("guide") => true,
        Some(o) => return Err(format!("unknown mode {o:?} (act, guide)")),
    };
    let preview = match a.value("--preview") {
        None | Some("off") => false,
        Some("on") => true,
        Some(o) => return Err(format!("--preview {o:?}: on or off")),
    };
    let mut safety = safety::Settings::default();
    if let Some(k) = flag_or_env(a, "--stop-key", "SKYCLIMB_STOP_KEY") {
        safety.stop_chord = k;
    }
    safety.quiet = Duration::from_millis(a.num("--quiet-ms", safety.quiet.as_millis() as u64)?);
    use std::sync::atomic::Ordering::Relaxed;
    keys::PASTE_TYPING.store(on_off(a, "--paste-typing")?, Relaxed);
    notes::AUTO.store(on_off(a, "--notes")?, Relaxed);
    queue::PERSIST.store(on_off(a, "--queue-file")?, Relaxed);
    approve::AUDIT_NAMES.store(on_off(a, "--audit-names")?, Relaxed);
    // Pictures are on unless the user starts the engine with `--images off`.
    extras::IMAGES.store(a.value("--images").is_none() || on_off(a, "--images")?, Relaxed);
    keys::DRAG.store(on_off(a, "--drag")?, Relaxed);
    // Bypass covers drag and paste typing; leaving it puts the flags' own values back.
    keys::bypass_extras(approvals == approve::Mode::Bypass);
    Ok(serve::ServeOpts {
        log: a.flag("--log"),
        cfg: act::Config {
            pointer: pointer_settings(a)?,
            safety,
            approvals,
            guide,
            preview,
            link: link_mode(a)?,
        },
        pipe: a.value("--control-pipe").unwrap_or("skyclimb-control").to_string(),
        test_control: test_control(a)?,
        unpaired_control: on_off(a, "--unpaired-control")?,
        sessions: on_off(a, "--sessions")?,
    })
}

/// An `on|off` flag, off when absent.
fn on_off(a: &Args, name: &str) -> Result<bool, String> {
    match a.value(name) {
        None | Some("off") => Ok(false),
        Some("on") => Ok(true),
        Some(o) => Err(format!("{name} {o:?}: on or off")),
    }
}

/// `--test-control` exists only in builds with the `test-control` feature (mcp-check builds).
fn test_control(a: &Args) -> Result<bool, String> {
    let on = a.flag("--test-control");
    if on && !cfg!(feature = "test-control") {
        return Err("--test-control is only in builds made with --features test-control (for mcp-check)".into());
    }
    Ok(on)
}

/// `--in-process`, else a worker process, with a warm standby only with `--standby on`. The standby
/// costs about 13 MB of working set and saves about 25 ms on a recovery that follows a 5 s hang.
fn link_mode(a: &Args) -> Result<link::Mode, String> {
    if a.flag("--in-process") {
        return Ok(link::Mode::Thread);
    }
    let standby = match a.value("--standby") {
        Some("on") => true,
        None | Some("off") => false,
        Some(o) => return Err(format!("--standby {o:?}: on or off")),
    };
    Ok(link::Mode::Process { standby })
}

fn parse_hwnd(s: &str) -> Result<isize, String> {
    let r = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        isize::from_str_radix(hex, 16)
    } else {
        s.parse()
    };
    r.map_err(|_| format!("bad hwnd: {s}"))
}

fn limits(a: &Args) -> Result<Limits, String> {
    Ok(Limits {
        node_budget: a.num("--budget", 5000)? as usize,
        deadline: Duration::from_millis(a.num("--deadline-ms", 3000)?),
    })
}

fn strategy(a: &Args) -> Result<Strategy, String> {
    let s = a.value("--strategy").unwrap_or("subtree");
    Strategy::parse(s).ok_or_else(|| format!("unknown strategy {s}"))
}

fn cmd_windows(a: &Args) -> Result<(), String> {
    let titles = a.flag("--titles");
    let mut count = 0;
    println!(
        "{:<12} {:>7} {:<28} {:>9}{}",
        "hwnd",
        "pid",
        "process",
        "title_len",
        if titles { "  title" } else { "" }
    );
    for h in win32::top_level_windows() {
        let w = win32::info(h);
        if !w.is_app_window() {
            continue;
        }
        count += 1;
        let t = if titles {
            format!("  {}", outline::quote(&win32::title(h)))
        } else {
            String::new()
        };
        println!("0x{:<10x} {:>7} {:<28} {:>9}{}", w.hwnd, w.pid, w.process, w.title_len, t);
    }
    println!("{count} windows");
    Ok(())
}

fn print_snapshot(worker: &Worker, h: isize, s: Strategy, l: Limits) -> Result<(), String> {
    let res = worker
        .run(Duration::from_secs(30), move |u| u.acquire(h, s, l))
        .map_err(|e| format!("UIA job: {e:?}"))??;
    let t = Instant::now();
    let o = outline::render(&res.nodes);
    let render_us = t.elapsed().as_micros();
    print!("{}", o.text);
    eprintln!(
        "-- {} nodes, {} lines, {} bytes (~{} tokens), {} UIA calls, acquire {:.2} ms (in calls {:.2} ms), render {:.2} ms{}",
        res.nodes.len(),
        o.lines,
        o.text.len(),
        o.text.len() / 4,
        res.uia_calls,
        res.total_us as f64 / 1000.0,
        res.call_us as f64 / 1000.0,
        render_us as f64 / 1000.0,
        res.truncated.map(|t| format!(", truncated by {t}")).unwrap_or_default()
    );
    Ok(())
}

fn cmd_snapshot(a: &Args) -> Result<(), String> {
    apps::set_profile(a.value("--profile"))?;
    let s = strategy(a)?;
    let l = limits(a)?;
    let worker = Worker::spawn(2000, 5000)?;
    if let Some(key) = a.value("--launch") {
        let t = apps::by_key(key).ok_or_else(|| format!("unknown or unavailable target {key}"))?;
        let scratch = if key == "notepad" {
            Some(apps::Scratch::create("snapshot").map_err(|e| e.to_string())?)
        } else {
            None
        };
        let t = match &scratch {
            Some(sc) => t.with_scratch(sc),
            None => t,
        };
        let launched = apps::launch(&t)?;
        std::thread::sleep(t.settle);
        let r = print_snapshot(&worker, launched.hwnd, s, l);
        match &scratch {
            Some(sc) => {
                mutate::finish_notepad(&worker, launched, sc);
            }
            None => {
                let c = launched.close(|_| {});
                eprintln!("-- closed: {}", c.closed);
            }
        }
        return r;
    }
    let h = parse_hwnd(a.value("--hwnd").ok_or("snapshot needs --hwnd or --launch")?)?;
    if !win32::is_window(h) {
        return Err(format!("0x{h:x} is not a window"));
    }
    print_snapshot(&worker, h, s, l)
}

fn footprint() {
    let exe = std::env::current_exe().ok();
    let size = exe.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len());
    let mem = win32::memory();
    println!();
    println!("== footprint ==");
    if let Some(sz) = size {
        println!("binary: {} bytes ({:.2} MB)", sz, sz as f64 / 1_048_576.0);
    }
    if let Some(m) = mem {
        println!(
            "process now: working set {:.1} MB, peak working set {:.1} MB, private bytes {:.1} MB",
            m.working_set as f64 / 1_048_576.0,
            m.peak_working_set as f64 / 1_048_576.0,
            m.private_bytes as f64 / 1_048_576.0
        );
    }
}

fn run() -> Result<(), String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // No arguments (a double-click, or `skyclimb` in a console): start the voice pop-up and everything it needs.
    // Options alone (`skyclimb --hotkey F9`) also mean `up`.
    let (cmd, a) = match argv.first() {
        None => ("up".to_string(), Args(Vec::new())),
        Some(f) if f.starts_with('-') && !matches!(f.as_str(), "-h" | "--help") => ("up".to_string(), Args(argv.clone())),
        Some(f) => (f.clone(), Args(argv[1..].to_vec())),
    };
    // Physical pixels everywhere (UIA rects, window rects, the overlay). Set before any window or COM work.
    // `dpi-check --unaware` skips it to show what an unaware process sees.
    if !(cmd == "dpi-check" && a.flag("--unaware")) {
        win32::set_process_per_monitor_v2();
    }
    match cmd.as_str() {
        "up" => launcher::up(&a.0),
        "doctor" => launcher::doctor(&a.0),
        "restart-check" => launcher::restart_check(),
        "dpi-check" => check::dpi_run(),
        "guide-demo" => check::guide_demo(),
        "test-probe" => check::test_probe(&a.0),
        "serve" => serve::run(serve_opts(&a)?),
        "attach" => hub::attach(a.value("--control-pipe").ok_or("attach --control-pipe NAME")?),
        "uia-worker" => link::worker_main(),
        "worker-bench" => wbench::run(a.num("--n", 200)? as usize, a.flag("--charmap")),
        "mcp-check" => {
            let modes = a
                .value("--pointer")
                .unwrap_or("off")
                .split(',')
                .map(pointer::Mode::parse)
                .collect::<Result<Vec<_>, _>>()?;
            check::run(check::Opts {
                notepad: a.flag("--notepad"),
                modes,
                gap: Duration::from_millis(a.num("--gap-ms", 0)?),
                baseline: a.value("--baseline").map(std::path::PathBuf::from),
                in_process: a.flag("--in-process"),
                flows: a
                    .value("--only")
                    .map(|s| s.split(',').map(|x| x.trim().to_string()).collect())
                    .unwrap_or_default(),
            })
        }
        "test-window" => {
            let at = match a.value("--at") {
                Some(v) => {
                    let (x, y) = v.split_once(',').ok_or("--at X,Y")?;
                    Some((x.trim().parse().map_err(|_| "--at X,Y")?, y.trim().parse().map_err(|_| "--at X,Y")?))
                }
                None => None,
            };
            let hang = a.value("--hang-ms").map(|_| a.num("--hang-ms", 0)).transpose()?;
            sys::testwin::PLAIN.store(a.flag("--plain"), std::sync::atomic::Ordering::Relaxed);
            sys::testwin::R4.store(a.flag("--r4"), std::sync::atomic::Ordering::Relaxed);
            sys::testwin::run(
                a.value("--title").unwrap_or(sys::testwin::TITLE),
                at,
                hang,
                a.flag("--topmost"),
                a.flag("--guide"),
            )
        }
        "notes" => notes::cli(&a.0),
        // Test builds only: one message on a control pipe and its reply (benchmarks ask for scenes).
        #[cfg(feature = "test-control")]
        "pipe-send" => {
            let (Some(name), Some(msg)) = (a.0.first(), a.0.get(1)) else {
                return Err("usage: skyclimb pipe-send PIPE MESSAGE".into());
            };
            crate::sys::pipe::set_pair(std::env::var("SKYCLIMB_PAIR").ok());
            let r = crate::sys::pipe::send_long(name, msg, 1 << 20)?;
            println!("{}", r.replace("%0A", "\n").replace("%0D", "\r").replace("%25", "%"));
            Ok(())
        }
        // The screen store's optional icon detector: status, or fetch the pinned file (the user asks).
        "models" => {
            use skyclimb_perceive::models;
            match a.0.first().map(String::as_str) {
                Some("fetch") => models::fetch().map(|p| println!("ok: {}", p.display())),
                Some("import") => {
                    let src = a.0.get(1).ok_or("models import <file>")?;
                    models::import(std::path::Path::new(src)).map(|p| println!("ok: {}", p.display()))
                }
                _ => {
                    match models::best() {
                        Some(p) => println!("detector model: installed ({})", p.display()),
                        None => println!("detector model: not installed (skyclimb models fetch, about 77 MB)"),
                    }
                    Ok(())
                }
            }
        }
        "windows" => cmd_windows(&a),
        "snapshot" => cmd_snapshot(&a),
        "bench" => {
            apps::set_profile(a.value("--profile"))?;
            let strategies = a
                .value("--strategies")
                .unwrap_or("subtree,children")
                .split(',')
                .map(|s| Strategy::parse(s.trim()).ok_or_else(|| format!("unknown strategy {s}")))
                .collect::<Result<Vec<_>, _>>()?;
            let only = a
                .value("--only")
                .map(|s| s.split(',').map(|x| x.trim().to_string()).collect())
                .unwrap_or_default();
            let opts = bench::BenchOpts {
                n: a.num("--n", 30)? as usize,
                strategies,
                only,
                limits: limits(&a)?,
                job_timeout: Duration::from_secs(a.num("--job-timeout-s", 20)?),
            };
            let mut log = log::RunLog::create(&format!("{}-bench", win32::local_timestamp())).map_err(|e| e.to_string())?;
            println!("log: {}", log.path.display());
            bench::run(&opts, &mut log)?;
            log.flush();
            footprint();
            Ok(())
        }
        "mutate-demo" => {
            let mut log = log::RunLog::create(&format!("{}-mutate", win32::local_timestamp())).map_err(|e| e.to_string())?;
            println!("log: {}", log.path.display());
            mutate::run(&mut log)?;
            footprint();
            Ok(())
        }
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
