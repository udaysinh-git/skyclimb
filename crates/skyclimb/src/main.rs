//! skyclimb: Windows desktop outlines and actions through UI Automation, served over MCP.
#![deny(unsafe_code)]

mod act;
mod apps;
mod bench;
mod check;
mod diff;
mod log;
mod mutate;
mod outline;
mod pointer;
mod serve;
mod session;
#[allow(unsafe_code)]
mod sys;

use std::process::ExitCode;
use std::time::{Duration, Instant};

use sys::uia::{Limits, Strategy, Worker};
use sys::win32;

const USAGE: &str = "\
skyclimb

usage:
  skyclimb serve [--log] [--pointer off|instant|fast|balanced|deliberate] [--pointer-visible-in-capture]
                                  MCP server over stdio (--log: timings only, to runs/)
                                  --pointer defaults to SKYCLIMB_POINTER, then fast
  skyclimb mcp-check [--no-notepad] [--pointer off,instant,fast] [--gap-ms N]
                                  drive `serve` over MCP against Calculator (once per pointer mode,
                                  default off) and a Notepad scratch tab; --gap-ms pauses before each act
  skyclimb dpi-check [--unaware]  compare UIA and window rects of a Calculator it launches
  skyclimb windows [--titles]
  skyclimb snapshot --hwnd <h> [--strategy subtree|children|walker] [--budget N] [--deadline-ms N]
  skyclimb snapshot --launch <target> [--strategy ...]   launch a bench target, print its outline, close it
  skyclimb bench [--n 30] [--strategies subtree,children] [--only key,key] [--budget N] [--deadline-ms N]
  skyclimb mutate-demo

bench targets: notepad calculator explorer settings terminal browser-blank browser-heavy vscode office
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
    let Some(cmd) = argv.first().cloned() else {
        print!("{USAGE}");
        return Ok(());
    };
    let a = Args(argv[1..].to_vec());
    // Physical pixels everywhere (UIA rects, window rects, the overlay). Set before any window or COM work.
    // `dpi-check --unaware` skips it to show what an unaware process sees.
    if !(cmd == "dpi-check" && a.flag("--unaware")) {
        win32::set_process_per_monitor_v2();
    }
    match cmd.as_str() {
        "dpi-check" => check::dpi_run(),
        "serve" => serve::run(a.flag("--log"), pointer_settings(&a)?),
        "mcp-check" => {
            let modes = a
                .value("--pointer")
                .unwrap_or("off")
                .split(',')
                .map(pointer::Mode::parse)
                .collect::<Result<Vec<_>, _>>()?;
            check::run(!a.flag("--no-notepad"), &modes, Duration::from_millis(a.num("--gap-ms", 0)?))
        }
        "windows" => cmd_windows(&a),
        "snapshot" => cmd_snapshot(&a),
        "bench" => {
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
